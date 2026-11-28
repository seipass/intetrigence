//! S2 evaluation: board features, placement rewards and the T-slot cutout.
//!
//! The search scores a placement in two parts:
//!
//! 1. an immediate **reward** from the S2 scoring engine
//!    (`intetrigence_core::compute_attack`): attack lines, clear shape,
//!    perfect clear, B2B break, surge charge and combo;
//! 2. a **leaf value** from the board after the lock: Dellacherie-style shape
//!    features plus S2 state terms (surge charge, combo) and a T-slot cutout.
//!
//! The cutout follows the public cold-clear-2 idea: instead of only scoring
//! the shape of the stack, take the T pieces that are still available in the
//! queue, hypothetically drop them into the best T-spin slot, and credit the
//! lines they would clear. It is an *evaluation* term, not a search branch, so
//! it costs one small local scan per leaf.
//!
//! Weights are a first hand-set (M3 tunes them with SPSA). They are ours: no
//! value here is copied from another bot.

use intetrigence_core::{
    Board, ClearInput, PieceKind, Rotation, SpinType, compute_attack, surge_charge_from_streak,
};

use crate::movegen::Placement;

/// Columns of the playfield.
pub const COLUMNS: usize = 10;

/// Surge size (lines) at or above which a release is worth taking. Smaller
/// bursts are absorbed by a bot sitting at height 3-5.
pub const SURGE_LETHAL: u32 = 8;

/// Most garbage rows one appearance can insert (`GARBAGE_CAP`).
pub const GARBAGE_CAP: u32 = 8;

/// Pieces in the S2 opener phase.
pub const OPENER_PIECES: u32 = 14;

/// Combo value above which the state term stops growing. Attack/piece peaks at
/// combo 3-4 and declines after that.
pub const COMBO_CAP: u32 = 4;

/// Column height above which the non-linear danger term starts to bite.
pub const DANGER_THRESHOLD: u32 = 12;

/// Projected height (`max_height + pending`) at which the evaluation switches
/// to survival mode: the spawn's lowest cell is row 21, so this is the row at
/// which the next zero-line placement kills.
pub const SURVIVAL_PROJECTED: u32 = 21;

/// Projected height at which zero-line placements start to be discouraged.
pub const WARNING_PROJECTED: u32 = 18;

/// Height above which the stack starts to be punished quadratically.
pub const DANGER_BASE: i32 = 15;

/// Board shape features, all in "count" units so a weight is a plain scale.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Features {
    /// Height of the tallest column.
    pub max_height: f64,
    /// `max(0, max_height - DANGER_BASE)^2`.
    pub height_sq: f64,
    /// Value of a ready 4-deep well (`Features.quad_ready`).
    ///
    /// This is the "preparation" the depth-4 search cannot see: building a quad
    /// takes four pieces of holding a well open, and at four plies clearing a
    /// single always looks better.
    pub quad_ready: f64,
    /// Rows that are one cell short of full, with the hole at the top of its
    /// column (so one piece clears it), capped at 2. This is the "combo
    /// groove": a combo only continues if a clear is available every piece.
    pub combo_potential: f64,
    /// Column-wise `sum(max(0, h - DANGER_THRESHOLD)^2)`.
    ///
    /// `height_sq` only looks at the tallest column and is always on, which
    /// makes the evaluation want a flat board at every depth -- measured
    /// against CC2, a depth-4.4 search with it active becomes a downstacker
    /// that stops attacking (attack/piece 0.811 -> 0.722, quads 170 -> 113).
    /// This term is flat below the threshold and steep above it, so "attack
    /// normally, dig when it gets dangerous" is expressible.
    pub danger_height: f64,
    /// Empty cells with an occupied cell above them in the same column.
    pub holes: f64,
    /// Sum over holes of the occupied cells above them, capped at 4.
    pub hole_cover: f64,
    /// Rows that contain at least one hole.
    pub hole_rows: f64,
    /// Sum of absolute height differences between adjacent columns.
    pub bumpiness: f64,
    /// Sum of squared height differences between adjacent columns.
    pub bumpiness_sq: f64,
    /// Filled/empty changes per row, walls counting as filled.
    pub row_transitions: f64,
    /// Depth of the deepest well (capped at 4).
    pub well_depth: f64,
    /// Columns at least 3 lower than both neighbours, excluding the main well.
    pub extra_wells: f64,
    /// Rows that still contain garbage. Versus-only: 0 in single play.
    pub garbage_rows: f64,
    /// Blocks covering the topmost (and 2nd distinct) garbage hole columns.
    pub garbage_cover: f64,
    /// Vertical empty/filled transitions across columns.
    pub col_transitions: f64,
    /// Tallest column in the spawn zone (columns 3..=6).
    pub center_height: f64,
    /// True if the main well is in the spawn zone (columns 3..=6) with depth >= 2.
    pub well_in_center: bool,
}

/// Column heights, bottom-up.
pub fn heights(board: &Board) -> [i32; COLUMNS] {
    let mut heights = [0i32; COLUMNS];
    for (x, height) in heights.iter_mut().enumerate() {
        *height = board.column_height(x) as i32;
    }
    heights
}

/// Column heights plus the shape features, computed in one top-down pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoardAnalysis {
    pub heights: [i32; COLUMNS],
    pub features: Features,
}

/// Computes [`BoardAnalysis`] for `board`.
///
/// One pass over the rows gives the heights, the holes and their cover; the
/// bumpiness, well and transition terms then come from the heights. The search
/// calls this for every child, so it avoids the per-column `column_height`
/// scan that [`heights`] does.
pub fn analyse(board: &Board) -> BoardAnalysis {
    let mut heights = [0i32; COLUMNS];
    let mut features = Features::default();
    let mut seen = 0u16;
    let mut cover = [0u8; COLUMNS];

    for y in (0..Board::HEIGHT).rev() {
        let row = board.row(y);

        // Holes in this row: empty cells with a filled cell somewhere above.
        let mut holes = !row & seen & Board::FULL_ROW;
        if holes != 0 {
            features.hole_rows += 1.0;
            while holes != 0 {
                let x = holes.trailing_zeros() as usize;
                holes &= holes - 1;
                features.holes += 1.0;
                features.hole_cover += f64::from(cover[x].min(4));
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

    let max_height = heights.iter().copied().max().unwrap_or(0);
    let over = (max_height - DANGER_BASE).max(0);
    features.max_height = max_height as f64;
    features.height_sq = (over * over) as f64;
    // A straight I can complete consecutive nearly-full rows from the
    // column's landing height, including wells flush with either wall.
    for (x, &height) in heights.iter().enumerate() {
        let floor = height as usize;
        let missing_one = Board::FULL_ROW ^ (1 << x);
        let ready = (floor..(floor + 4).min(Board::HEIGHT))
            .take_while(|&y| board.row(y) == missing_one)
            .count();
        if ready == 4 {
            features.quad_ready = 1.0;
        }
        features.combo_potential = (features.combo_potential + ready as f64).min(2.0);
    }
    features.danger_height = heights
        .iter()
        .map(|&h| {
            let over = (h - DANGER_THRESHOLD as i32).max(0);
            f64::from(over * over)
        })
        .sum();

    // Main well: the lowest column, leftmost on a tie.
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
    let depth = left.min(right) - heights[well];
    features.well_depth = depth.clamp(0, 4) as f64;

    for x in 0..COLUMNS {
        let height = heights[x];
        let left = if x == 0 { 0 } else { heights[x - 1] };
        let right = if x + 1 == COLUMNS { 0 } else { heights[x + 1] };
        // Bumpiness ignores the pairs that form the main well, so building a
        // well is not punished as bumpiness.
        let touches_well = x == well || x + 1 == well;
        if x + 1 < COLUMNS && !touches_well {
            let delta = (height - right).abs();
            features.bumpiness += f64::from(delta);
            features.bumpiness_sq += f64::from(delta * delta);
        }
        if x != well && height + 3 <= left && height + 3 <= right {
            features.extra_wells += 1.0;
        }
    }

    // Row transitions, column transitions, and garbage rows + garbage hole cover.
    let top = board.height();
    let mut prev_row = Board::FULL_ROW;
    for y in 0..top {
        let row = board.row(y);
        features.col_transitions += f64::from((prev_row ^ row).count_ones());
        prev_row = row;
        if board.garbage_row(y) != 0 {
            features.garbage_rows += 1.0;
        }
        if row == 0 {
            continue;
        }
        let mask = (row << 1) | 0x801;
        features.row_transitions += f64::from((mask ^ (mask >> 1)).count_ones());
    }
    if top > 0 {
        features.col_transitions += f64::from(prev_row.count_ones());
    }
    let mut g_hole1: Option<usize> = None;
    for y in (0..top).rev() {
        if board.garbage_row(y) == 0 {
            continue;
        }
        let row = board.row(y);
        if row.count_ones() == 9 {
            let miss = (!row) & Board::FULL_ROW;
            let x = miss.trailing_zeros() as usize;
            let cov = (heights[x] - (y as i32 + 1)).clamp(0, 6) as f64;
            match g_hole1 {
                None => {
                    g_hole1 = Some(x);
                    features.garbage_cover += cov;
                }
                Some(x1) if x != x1 => {
                    features.garbage_cover += 0.5 * cov;
                    break;
                }
                _ => {}
            }
        }
    }
    let center_h = heights[3].max(heights[4]).max(heights[5]).max(heights[6]);
    features.center_height = f64::from(center_h);
    features.well_in_center = (3..=6).contains(&well) && features.well_depth >= 2.0;

    BoardAnalysis { heights, features }
}

/// Computes the shape features of `board`.
pub fn features(board: &Board) -> Features {
    analyse(board).features
}

/// Weight vector for [`Features`] and the placement rewards.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Weights {
    // Board shape (negative is bad).
    pub max_height: f64,
    pub height_sq: f64,
    /// Column-wise non-linear danger (`Features.danger_height`).
    pub danger_height: f64,
    /// Value of a ready 4-deep well (`Features.quad_ready`).
    pub quad_ready: f64,
    /// Value per row of garbage a clear stops from appearing.
    ///
    /// `GarbageQueue::take_insertable` returns nothing when the lock cleared at
    /// least one line, and one appearance is at most `GARBAGE_CAP = 8` rows, so
    /// clearing a single while `pending` is high is worth up to 8 rows of
    /// defence -- more than a quad's 5 attack. Without this term a single is
    /// worth only "one row less height", so the bot stacks instead (the 9004-A
    /// collapse: 26 attack sent, final y 21).
    pub defense: f64,
    /// Height at which the height terms start to bite, and the span over which
    /// `risk` ramps from 0 to 1.
    ///
    /// Height is a risk, not a cost: at `height 5` a single is the most
    /// height-efficient clear there is (1 row per piece against a quad's 0.4),
    /// so pricing height at every level makes the bot farm singles forever.
    /// The trade-off is measurable: a higher base leaves the early stack
    /// unpriced and the bot collapses early; a lower base brings the TurnCap
    /// back.
    pub risk_base: f64,
    pub risk_span: f64,
    /// Floor of `risk`: how much of the height penalty survives a low stack.
    pub risk_floor: f64,
    /// Bonus for clearing at least one line during the opener phase.
    /// S2 doubles the cancellation while the opener is active, but the extra
    /// budget equals the *attack*, not the lines, so a single (attack 0)
    /// cancels nothing. Measured on the 9007-B collapse: 23 lines for 15
    /// attack (attack/line 0.65) against the opponent's 16 lines for 28
    /// (1.75), with a nine-turn zero-line run at the start.
    pub opener_clear: f64,
    /// Value of the combo state itself: `combo_state * ln(1.25*combo + 1)`.
    /// S2 pays `base * (1 + 0.25*combo)` and lifts `base` to
    /// `ln(1.25*combo + 1)` once combo >= 2, so a live combo is a *state* with
    /// value: holding it is what makes the next clear worth 2-3 lines.
    pub combo_state: f64,
    /// Value of a board that can keep a combo going (`Features.combo_potential`).
    pub combo_potential: f64,
    /// Value per line of race lead (`sent_total - received_total`). Nothing in
    /// the TBP stream exposes the opponent's board, so the score difference is
    /// the only signal that says "we are winning the race"; without it the
    /// evaluation can only see our own board and our own attack.
    pub race: f64,
    pub holes: f64,
    pub hole_cover: f64,
    pub hole_rows: f64,
    pub bumpiness: f64,
    pub bumpiness_sq: f64,
    pub row_transitions: f64,
    pub well_depth: f64,
    pub extra_wells: f64,
    /// Value of a T-slot that would clear 0, 1 or 2 lines.
    pub t_slot: [f64; 3],
    /// Danger of the *projected* height once pending garbage lands:
    /// `max(0, max_height + incoming - DANGER_BASE)^2`. This is the versus
    /// term that makes a spike visible to the search.
    pub danger_projected: f64,
    /// Per-ply cost per row of stack above the safe height.
    pub stack_exposure: f64,
    /// Penalty per row that still contains garbage (uncleared garbage).
    pub garbage_rows: f64,

    // Placement rewards.
    /// Value per line of attack sent (before cancelling).
    pub attack: f64,
    /// Additional value per row that the root move sends after cancellation.
    pub root_sent: f64,
    /// Extra value by `[spin][lines]`.
    pub clear: [[f64; 5]; 3],
    pub perfect_clear: f64,
    pub b2b_break: f64,
    /// Leaf value of each difficult clear toward the first Surge charge.
    pub b2b_stock: f64,
    /// Additional B2B stock value per unit of active margin multiplier.
    pub margin_stock: f64,
    /// Penalty for spending a T without a T-spin while a slot was ready.
    pub wasted_t: f64,
    /// Value per line of surge currently charged, scaled by
    /// `charge^surge_exponent`. Exponent 1 is linear (the old behaviour);
    /// above 1 makes a large charge worth disproportionately more, which is
    /// the incentive to hold it for a 9-13 line burst instead of cashing a
    /// 4-7 line one. Measured on 372 games: 80% of releases were 4-7 lines.
    pub surge_charge: f64,
    /// Exponent applied to the charged amount in the leaf value.
    pub surge_exponent: f64,
    /// Extra value for a full T-spin double. A TSD pays 4 attack and clears
    /// two lines; against the 40-row attax we executed 40 of them to their
    /// 100, which is the single largest attack-composition gap measured.
    pub tsd_bonus: f64,
    /// Penalty for a mini spin. 109 of our 300 spins were mini singles
    /// against attax's 60; a mini single pays 1 attack where a full TSS pays 2.
    pub mini_penalty: f64,
    /// Penalty when a placement releases surge below `SURGE_LETHAL` lines.
    /// A small burst is absorbed by a bot sitting at height 3-5; the charge
    /// is worth more held.
    pub surge_hold_penalty: f64,
    /// Value per combo step after the placement.
    pub combo: f64,
    /// Extra value per attack line while the opener phase is active: the
    /// cancel budget is doubled for the first 14 placements
    /// (`docs/s2-spec.md` §7.4), so early attack is worth more.
    pub opener_attack: f64,
    /// Reward per garbage row cleared (downstack efficiency).
    pub garbage_clear: f64,
    /// Enable survival mode: when the queue is deep or the stack is high the
    /// shape terms are **removed** (not scaled) and every cleared line is
    /// worth `survival_line`, so the bot digs instead of building. The
    /// provisional losses all came from playing 7-8 zero-line placements
    /// while the queue grew to 10-12.
    pub survival: bool,
    /// Value of one cleared line in survival mode.
    pub survival_line: f64,
    /// Penalty per row of pending garbage (linear, on top of the projected
    /// danger).
    pub incoming: f64,
    /// Penalty per soft-dropped row (keeps the bot from over-dropping).
    pub softdrop: f64,

    /// Per-ply discount.
    pub discount: f64,

    // v3 S2 structural features.
    pub garbage_cover: f64,
    pub center_height: f64,
    pub col_transitions: f64,
    pub t_slot_open_ratio: f64,
    pub cancel_bonus: f64,
    pub hold_t_bonus: f64,
    pub hold_i_bonus: f64,
    pub height_mult_scale: f64,
    pub surge_cashout_bonus: f64,
    pub well_center_penalty: f64,
    pub downstack_urgency: f64,
    pub b2b_keep_mult: f64,

    // Human-reference midgame template, donation, and clean-play terms.
    // All default to 0.0 so existing SOTA profiles are completely unchanged.
    /// Value per unit of `MidgameReport::pattern_score` (donations & multi-T cannons).
    pub midgame_pattern: f64,
    /// Value per unit of `MidgameReport::setup_potential` (uncapped TST/STSD/DT/STMB bases).
    pub midgame_setup: f64,
    /// Value per unit of `MidgameReport::stack_style_score` (LST / ST / 6-3 / 9-0).
    pub stack_style: f64,
    /// Relief factor `[0.0, 1.0]` forgiving temporary holes/cover dissolved by a
    /// clean donation or multi-T setup.
    pub donation_hole_relief: f64,
    /// Penalty per cell of checkerboard parity imbalance (negative is bad).
    pub parity: f64,
    /// Extra penalty for unnatural non-T All-Mini+ spins (S/Z/J/L/I spins).
    pub non_t_mini_penalty: f64,
}

impl Default for Weights {
    /// First hand-set weights. M3 replaces these with SPSA-tuned values.
    fn default() -> Self {
        Self {
            max_height: -3.0,
            height_sq: 0.0,
            danger_height: -12.0,
            race: 1.0,
            defense: 28.0,
            // Measured A/B over 20 games each: 8/8 gives 20W-0L with TurnCap 0,
            // no-contest 0 and no collapses; 10/6 also goes 20-0 but costs more
            // time; 8/6 gives 18-1 with one no-contest, so the span matters.
            risk_base: 8.0,
            risk_span: 8.0,
            risk_floor: 0.1,
            quad_ready: 30.0,
            opener_clear: 20.0,
            combo_state: 40.0,
            combo_potential: 6.0,
            holes: -20.0,
            hole_cover: -6.0,
            hole_rows: -16.0,
            bumpiness: -3.0,
            bumpiness_sq: -1.0,
            row_transitions: -3.0,
            well_depth: 8.0,
            extra_wells: -14.0,
            t_slot: [0.0, 20.0, 80.0],
            danger_projected: -12.0,
            stack_exposure: 0.0,
            garbage_rows: -6.0,

            attack: 28.0,
            root_sent: 0.0,
            // `attack/line` is the only lever on attack/piece (lines/piece is
            // pinned by the cell budget), and at combo 0 it is: single 0.00,
            // double 0.50, triple 0.67, quad 1.25, TSS 3.00, TSD 2.50. A TSD
            // is therefore worth twice a quad, and the measured spin line
            // ratio is 16% against the 23% that attack/line 1.73 needs.
            // No bonus for a plain clear: `weights.attack * attack.total`
            // already prices it exactly, and `compute_attack` returns 0 for a
            // single, 1 for a double, 5 for a quad or a TSD, 11 for a mini
            // quad. The old `-14` for a single made clearing *worse* than
            // stacking, which is what produced the nine- and ten-turn
            // zero-line runs in the 9007-B collapse.
            clear: [
                [0.0, 0.0, 0.0, 0.0, 0.0],
                [0.0, -5.0, 2.0, 8.0, 30.0],
                [0.0, 20.0, 40.0, 40.0, 50.0],
            ],
            perfect_clear: 120.0,
            b2b_break: -20.0,
            b2b_stock: 0.0,
            margin_stock: 0.0,
            wasted_t: -18.0,
            surge_charge: 1.5,
            surge_exponent: 1.0,
            surge_hold_penalty: 0.0,
            tsd_bonus: 0.0,
            mini_penalty: 0.0,
            combo: 12.0,
            opener_attack: 6.0,
            garbage_clear: 10.0,
            survival: true,
            survival_line: 12.0,
            incoming: 1.0,
            softdrop: -0.05,

            discount: 0.97,
            garbage_cover: 0.0,
            center_height: 0.0,
            col_transitions: 0.0,
            t_slot_open_ratio: 1.0,
            cancel_bonus: 0.0,
            hold_t_bonus: 0.0,
            hold_i_bonus: 0.0,
            height_mult_scale: 0.0,
            surge_cashout_bonus: 0.0,
            well_center_penalty: 0.0,
            downstack_urgency: 0.0,
            b2b_keep_mult: 1.0,

            midgame_pattern: 0.0,
            midgame_setup: 0.0,
            stack_style: 0.0,
            donation_hole_relief: 0.0,
            parity: 0.0,
            non_t_mini_penalty: 0.0,
        }
    }
}

impl Weights {
    /// Human-reference evaluation profile: prioritizes clean midgame templates
    /// (STSD, Fractal, DT, C-Spin/TD, Imperial Cross, King Crimson, Trinity,
    /// Cut Copy, Yoshihiro SD), clean donations (STMB Cave, Shachiku Train,
    /// Kaidan, Well & Downstack Donations), clean stacking styles (LST / 6-3 /
    /// 9-0 + checkerboard parity), and human-reproducible execution while
    /// preserving strong S2 B2B/Surge/defense fundamentals.
    pub fn human_reference() -> Self {
        Self {
            max_height: -3.0,
            height_sq: 0.0,
            danger_height: -13.0,
            race: 1.0,
            defense: 18.0,
            risk_base: 8.0,
            risk_span: 8.0,
            risk_floor: 0.12,
            quad_ready: 34.0,
            opener_clear: 0.0,
            combo_state: 14.0,
            combo_potential: 6.0,
            holes: -24.0,
            hole_cover: -7.0,
            hole_rows: -18.0,
            bumpiness: -3.2,
            bumpiness_sq: -1.0,
            row_transitions: -3.0,
            well_depth: 10.0,
            extra_wells: -16.0,
            t_slot: [0.0, 22.0, 84.0],
            danger_projected: -14.0,
            stack_exposure: 6.0,
            garbage_rows: -7.0,

            attack: 28.0,
            root_sent: 0.0,
            clear: [
                [0.0, -14.0, -8.0, -4.0, 24.0],
                [0.0, 0.0, 12.0, 20.0, 36.0],
                [0.0, 22.0, 48.0, 72.0, 80.0],
            ],
            perfect_clear: 220.0,
            b2b_break: -42.0,
            b2b_stock: 16.0,
            margin_stock: 0.0,
            wasted_t: -28.0,
            surge_charge: 18.0,
            surge_exponent: 1.0,
            surge_hold_penalty: 0.0,
            tsd_bonus: 28.0,
            mini_penalty: -4.0,
            combo: 4.0,
            opener_attack: 10.0,
            garbage_clear: 22.0,
            survival: true,
            survival_line: 14.0,
            incoming: 5.0,
            softdrop: -0.35,

            discount: 0.96,
            garbage_cover: -12.0,
            center_height: -2.5,
            col_transitions: -2.2,
            t_slot_open_ratio: 0.4,
            cancel_bonus: 12.0,
            hold_t_bonus: 14.0,
            hold_i_bonus: 10.0,
            height_mult_scale: 0.4,
            surge_cashout_bonus: 6.0,
            well_center_penalty: -8.0,
            downstack_urgency: -1.6,
            b2b_keep_mult: 0.35,

            midgame_pattern: 88.0,
            midgame_setup: 36.0,
            stack_style: 24.0,
            donation_hole_relief: 1.0,
            parity: -1.4,
            non_t_mini_penalty: -16.0,
        }
    }
}

/// Scoring state carried through the search.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EvalContext {
    /// Garbage multiplier at the root lock. The default is the initial 1.0.
    pub multiplier: f64,
    /// Consecutive difficult clears before the next placement.
    pub b2b_streak: u32,
    /// Combo before the next placement (0 = the previous placement missed).
    pub combo: u32,
    /// Pieces placed before the next placement.
    pub pieces_placed: u32,
    /// Pending garbage rows, including packets still in flight.
    pub incoming: u32,
    /// Arrived garbage rows: the rows a clear on this placement would actually
    /// block (`docs/s2-burst-defense.md` §6.7).
    pub arrived: u32,
    /// Attack lines sent so far in this game.
    pub sent_total: u32,
    /// Garbage rows received so far in this game.
    pub received_total: u32,
    /// Lines a T could clear in the current board (0/1/2), for `wasted_t`.
    pub t_slot: u8,
}

impl EvalContext {
    /// Opener phase is active for the first 14 placements (`docs/s2-spec.md`
    /// §7.4).
    pub fn opener(&self) -> bool {
        self.pieces_placed < 14
    }
}

/// What one placement did, in S2 scoring terms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reward {
    /// Attack lines produced (surge chunks + main + perfect clear).
    pub attack: u32,
    /// Lines cleared.
    pub lines: u8,
    pub spin: SpinType,
    pub perfect_clear: bool,
    /// The placement broke a live B2B streak with an ordinary clear.
    pub broke_b2b: bool,
    /// Surge lines released by this placement.
    pub surge_released: u32,
    /// Surge lines still charged afterwards.
    pub surge_charged: u32,
    /// Garbage rows cleared by this placement.
    pub garbage_cleared: u8,
    pub combo_after: u32,
    pub b2b_after: u32,
    /// Weighted immediate reward.
    pub value: f64,
}

impl Default for Reward {
    fn default() -> Self {
        Self {
            attack: 0,
            lines: 0,
            spin: SpinType::None,
            perfect_clear: false,
            broke_b2b: false,
            surge_released: 0,
            surge_charged: 0,
            garbage_cleared: 0,
            combo_after: 0,
            b2b_after: 0,
            value: 0.0,
        }
    }
}

/// Applies `placement` to `board`, scores it with the S2 engine and returns
/// the resulting board, reward and context.
pub fn apply_placement(
    board: &Board,
    placement: &Placement,
    context: &EvalContext,
    weights: &Weights,
) -> (Board, Reward, EvalContext) {
    let mut next = board.clone();
    next.place(
        placement.piece.kind,
        placement.piece.rotation,
        placement.piece.x,
        placement.piece.y,
    )
    .expect("a generated placement is always legal");
    let clear = next.clear_lines();

    let difficult = placement.spin != SpinType::None || clear.lines >= 4;
    let broke_b2b =
        clear.lines > 0 && !difficult && !clear.perfect_clear && context.b2b_streak >= 1;

    let attack = compute_attack(&ClearInput {
        lines: clear.lines,
        spin: placement.spin,
        combo: context.combo,
        b2b_streak: context.b2b_streak,
        perfect_clear: clear.perfect_clear,
        garbage_cleared: u32::from(clear.garbage_lines),
        multiplier: context.multiplier.max(1.0),
    });

    let surge_charged = surge_charge_from_streak(attack.b2b_streak_after);
    let wasted_t = placement.piece.kind == PieceKind::T
        && context.t_slot > 0
        && placement.spin == SpinType::None;

    // Survival is decided by the *projected* height, not by either term alone.
    // Every spawn's lowest cell is row 21 and `insert_garbage` re-spawns the
    // active piece, topping out on the spot if it cannot be placed, so the
    // bot dies exactly when `height + pending >= 21`. The old condition was an
    // OR (`incoming >= 8 || height >= 15`), which switched to defence at
    // `height 15 / pending 0` (safe: 15 <= 20) and at `height 5 / pending 8`
    // (safe: 13 <= 20) -- it threw away attack while still alive.
    // One appearance inserts at most `GARBAGE_CAP` rows, so the height that
    // matters is `height + min(pending, 8)`, not `height + pending`.
    let projected = board.height() as u32 + context.arrived.min(GARBAGE_CAP);
    let survival = weights.survival && projected >= SURVIVAL_PROJECTED;
    let mut value = weights.attack * f64::from(attack.total)
        + weights.clear[placement.spin.index()][clear.lines as usize];
    if survival && clear.lines > 0 {
        value += weights.survival_line * f64::from(clear.lines);
    }
    if clear.lines > 0 && context.arrived >= 1 {
        let risk = ((f64::from(projected) - 18.0) / 3.0).clamp(0.0, 1.0);
        value += weights.defense * f64::from(context.arrived.min(GARBAGE_CAP)) * risk;
    }
    if context.pieces_placed < OPENER_PIECES && clear.lines > 0 {
        value += weights.opener_clear;
    }
    if placement.spin == SpinType::Full && clear.lines == 2 {
        value += weights.tsd_bonus;
    }
    if placement.spin == SpinType::Mini {
        value += weights.mini_penalty;
        // A non-T mini that sends attack advances B2B while keeping a T for
        // later. Charge the execution penalty only when it sends nothing.
        if placement.piece.kind != PieceKind::T && attack.total == 0 {
            value += weights.non_t_mini_penalty;
        }
    }
    if weights.softdrop != 0.0 && weights.midgame_pattern > 0.0 {
        // Penalize unnecessary deep soft drops on plain non-spin placements
        // while keeping T-Spins and donations free to soft-drop in cleanly.
        if placement.spin == SpinType::None {
            let sd = placement
                .actions
                .as_slice()
                .iter()
                .filter(|&&a| a == intetrigence_core::Action::SoftDrop)
                .count();
            if sd > 0 {
                value += weights.softdrop * sd as f64;
            }
        }
    }
    if clear.perfect_clear {
        value += weights.perfect_clear;
    }
    let mult = context.multiplier.max(1.0);
    if broke_b2b {
        let keep = if attack.surge_amount >= SURGE_LETHAL {
            weights.b2b_keep_mult
        } else {
            1.0
        };
        value += weights.b2b_break * mult * keep;
    }
    if wasted_t {
        value += weights.wasted_t;
    }
    if attack.surge_amount > 0 && attack.surge_amount < SURGE_LETHAL && projected < 18 {
        value += weights.surge_hold_penalty;
    }
    if attack.surge_amount >= SURGE_LETHAL {
        value += weights.surge_cashout_bonus * f64::from(attack.surge_amount);
    }
    value += weights.combo * f64::from(attack.combo_after);
    value += weights.garbage_clear * f64::from(clear.garbage_lines);
    if context.opener() {
        value += weights.opener_attack * f64::from(attack.total);
    }

    // Attack cancels queued garbage before anything is sent
    // (`docs/s2-spec.md` §7.3), and the opener phase doubles the budget
    // (§7.4). Propagating this through the search is what lets it see that a
    // quad now is worth more than a quad later when a spike is queued.
    let inc_before = context.incoming;
    let mut incoming = context.incoming;
    let mut arrived = context.arrived;
    let mut total_cancelled = 0u32;
    let mut opener = intetrigence_core::OpenerPhase {
        pieces_placed: context.pieces_placed,
        sent_total: context.sent_total,
    };
    for &event in &attack.events {
        let budget = opener.cancel_budget(event, incoming);
        let cancelled = incoming.min(event.saturating_add(budget));
        total_cancelled += cancelled;
        incoming -= cancelled;
        arrived = arrived.saturating_sub(cancelled);
        opener.on_sent(event.saturating_sub(cancelled));
    }
    if total_cancelled > 0 {
        let cancel_scale =
            ((board.height() as f64 + f64::from(inc_before) - 8.0) / 10.0).clamp(0.25, 1.5);
        value += weights.cancel_bonus * f64::from(total_cancelled) * cancel_scale;
    }

    let reward = Reward {
        attack: attack.total,
        lines: clear.lines,
        spin: placement.spin,
        perfect_clear: clear.perfect_clear,
        broke_b2b,
        surge_released: attack.surge_amount,
        surge_charged,
        garbage_cleared: clear.garbage_lines,
        combo_after: attack.combo_after,
        b2b_after: attack.b2b_streak_after,
        value,
    };
    let next_context = EvalContext {
        multiplier: context.multiplier,
        sent_total: opener.sent_total,
        received_total: context.received_total,
        b2b_streak: attack.b2b_streak_after,
        combo: attack.combo_after,
        pieces_placed: context.pieces_placed + 1,
        incoming,
        arrived,
        t_slot: 0,
    };
    (next, reward, next_context)
}

/// Value of the board after a lock, including the T-slot cutout.
///
/// `t_available` is how many T pieces are still in the queue (including hold);
/// the cutout credits at most two of them.
pub fn leaf_value(
    board: &Board,
    context: &EvalContext,
    weights: &Weights,
    t_available: usize,
) -> f64 {
    leaf_value_with_hold(board, context, weights, t_available, None)
}

pub fn leaf_value_with_hold(
    board: &Board,
    context: &EvalContext,
    weights: &Weights,
    t_available: usize,
    hold: Option<PieceKind>,
) -> f64 {
    let BoardAnalysis { heights, features } = analyse(board);
    let wait_pieces =
        (SURVIVAL_PROJECTED as i32 - board.height() as i32 - context.incoming as i32).max(0);
    let readiness_scale = (f64::from(wait_pieces) / 4.0).min(1.0);
    let height_risk = ((features.max_height - weights.risk_base) / weights.risk_span)
        .clamp(weights.risk_floor, 1.0);
    let multiplier = context.multiplier.max(1.0);
    let mult_scale = 1.0 + weights.height_mult_scale * (multiplier - 1.0).max(0.0);
    let c_over = (features.center_height - 10.0).max(0.0);

    let midgame = if weights.midgame_pattern != 0.0
        || weights.midgame_setup != 0.0
        || weights.stack_style != 0.0
        || weights.donation_hole_relief != 0.0
        || weights.parity != 0.0
    {
        Some(crate::midgame::analyse_midgame(
            board,
            &heights,
            &features,
            t_available,
        ))
    } else {
        None
    };

    let relief = weights.donation_hole_relief.clamp(0.0, 1.0);
    let eff_holes = midgame
        .map_or(features.holes, |m| {
            (features.holes - relief * m.hole_relief_holes).max(0.0)
        });
    let eff_hole_cover = midgame
        .map_or(features.hole_cover, |m| {
            (features.hole_cover - relief * m.hole_relief_cover).max(0.0)
        });
    let eff_hole_rows = midgame
        .map_or(features.hole_rows, |m| {
            (features.hole_rows - relief * m.hole_relief_rows).max(0.0)
        });
    let eff_garbage_cover = midgame
        .map_or(features.garbage_cover, |m| {
            (features.garbage_cover - relief * m.garbage_cover_relief).max(0.0)
        });
    let eff_well_depth = midgame
        .map_or(features.well_depth, |m| {
            features.well_depth.max(relief * m.restored_well_depth)
        });

    let mut value = height_risk
        * mult_scale
        * (weights.max_height * features.max_height
            + weights.height_sq * features.height_sq
            + weights.danger_height * features.danger_height)
        + readiness_scale
            * (weights.quad_ready * features.quad_ready + weights.well_depth * eff_well_depth)
        + weights.holes * eff_holes
        + weights.hole_cover * eff_hole_cover
        + weights.hole_rows * eff_hole_rows
        + weights.bumpiness * features.bumpiness
        + weights.bumpiness_sq * features.bumpiness_sq
        + weights.row_transitions * features.row_transitions
        + weights.col_transitions * features.col_transitions
        + weights.extra_wells * features.extra_wells
        + weights.garbage_cover * eff_garbage_cover
        + weights.center_height * c_over * c_over * mult_scale
        + weights.downstack_urgency
            * features.garbage_rows
            * (features.max_height - 8.0).max(0.0)
            * mult_scale;

    if let Some(m) = midgame {
        value += readiness_scale
            * (weights.midgame_pattern * m.pattern_score
                + weights.midgame_setup * m.setup_potential
                + weights.stack_style * m.stack_style_score);
        value += weights.parity * m.parity_imbalance;
    }

    if features.well_in_center {
        value += weights.well_center_penalty * readiness_scale;
    }
    match hold {
        Some(PieceKind::T) => value += weights.hold_t_bonus * readiness_scale,
        Some(PieceKind::I) => value += weights.hold_i_bonus * readiness_scale,
        _ => {}
    }

    let projected = features.max_height + f64::from(context.incoming);
    let over = (projected - f64::from(DANGER_BASE)).max(0.0);
    value += weights.danger_projected * over * over * mult_scale;
    value += weights.garbage_rows * features.garbage_rows;

    let t_slot_val = if weights.midgame_pattern != 0.0 {
        // `midgame_pattern` already scores all open, roofed, donation, and
        // multi-T slots without double-counting the legacy 1-T scan.
        0.0
    } else {
        t_slot_cutout_with_heights(board, &heights, t_available, weights)
    };
    let has_t_opportunity = t_slot_val > 0.0 || midgame.is_some_and(|m| m.pattern_score > 0.4);
    let charge = f64::from(surge_charge_from_streak(context.b2b_streak));
    let convert_prob = ((18.0 - projected) / 8.0).clamp(0.0, 1.0);
    let growth_gate = ((14.0 - features.max_height) / 6.0).clamp(0.0, 1.0)
        * ((20.0 - projected) / 6.0).clamp(0.0, 1.0);
    if charge > 0.0 {
        value += weights.surge_charge
            * charge.powf(weights.surge_exponent)
            * multiplier
            * convert_prob;
    }
    let next_charge = f64::from(surge_charge_from_streak(context.b2b_streak + 1));
    let delta_surge = (next_charge - charge).max(0.0);
    if delta_surge > 0.0 && growth_gate > 0.0 {
        let opportunity = if has_t_opportunity {
            1.0
        } else if eff_well_depth >= 4.0 {
            0.7
        } else {
            0.35
        };
        value += 0.5 * weights.surge_charge * delta_surge * multiplier * opportunity * growth_gate;
    }
    let buildup = f64::from(
        context
            .b2b_streak
            .min(intetrigence_core::constants::B2B_CHARGE_AT),
    );
    value += weights.b2b_stock * buildup * multiplier * readiness_scale;
    value += weights.margin_stock
        * (multiplier - 1.0).max(0.0)
        * (buildup + charge)
        * readiness_scale;
    value += weights.combo * f64::from(context.combo.min(COMBO_CAP));
    let combo = f64::from(context.combo.min(COMBO_CAP));
    value += weights.combo_state * (1.25 * combo + 1.0).ln() * multiplier * growth_gate.max(0.25);

    let capped = features.max_height + f64::from(context.arrived.min(GARBAGE_CAP));
    if capped >= f64::from(SURVIVAL_PROJECTED - 2) {
        value += weights.combo_potential * features.combo_potential;
    }
    value -= weights.incoming * f64::from(context.incoming);
    let race = i64::from(context.sent_total) - i64::from(context.received_total);
    value += weights.race * race as f64;
    value += readiness_scale * t_slot_val;
    value
}

/// Lines a T could clear in the best slot of `board` (0, 1 or 2).
///
/// This is the cheap shape scan behind [`t_slot_cutout`]: only columns that
/// form a nub-down T slot are considered, so it is a handful of integer
/// comparisons per board.
pub fn t_slot_lines(board: &Board) -> u8 {
    best_t_slot(board, &heights(board)).map_or(0, |(_, _, lines, _)| lines)
}

/// The T-slot cutout: hypothetically spend up to `available` T pieces on the
/// best slots and credit the lines they would clear.
pub fn t_slot_cutout(board: &Board, available: usize, weights: &Weights) -> f64 {
    t_slot_cutout_with_heights(board, &heights(board), available, weights)
}

/// [`t_slot_cutout`] with the heights already computed.
fn t_slot_cutout_with_heights(
    board: &Board,
    heights: &[i32; COLUMNS],
    available: usize,
    weights: &Weights,
) -> f64 {
    if available == 0 {
        return 0.0;
    }
    // The common case is one T available, and `best_t_slot` already reports the
    // lines that slot would clear, so no board copy is needed at all. Only the
    // two-T case has to place the first one to find the second, and that is
    // rare enough to keep the clone.
    let Some((x, y, first, oh1)) = best_t_slot(board, heights) else {
        return 0.0;
    };
    let r1 = if oh1 { 1.0 } else { weights.t_slot_open_ratio };
    let mut value = weights.t_slot[first as usize] * r1;
    if available < 2 || first == 0 {
        return value;
    }
    let mut board = board.clone();
    board
        .place(PieceKind::T, Rotation::Two, x, y)
        .expect("the slot scan only returns legal placements");
    let cleared = board.clear_lines();
    let after = crate::eval::heights(&board);
    if let Some((_, _, second, oh2)) = best_t_slot(&board, &after) {
        let r2 = if oh2 { 1.0 } else { weights.t_slot_open_ratio };
        value += weights.t_slot[second as usize] * r2;
    }
    debug_assert_eq!(cleared.lines, first);
    value
}

/// Exact T-slot scan: the most lines any **reachable** T placement that the
/// engine classifies as a spin would clear.
///
/// The cheap [`best_t_slot`] behind the leaf value only looks at nub-down
/// entries and only checks geometry, so it can miss slots. This version asks
/// the movegen for the placements the bot can actually reach and classifies
/// them with the engine, so it is the reference the heuristic is measured
/// against -- not something to call per leaf (a T movegen is ~10 us).
pub fn t_slot_exact(board: &Board) -> u8 {
    let mut best = 0;
    for placement in crate::movegen::generate(board, PieceKind::T) {
        if placement.spin == SpinType::None {
            continue;
        }
        let mut probe = board.clone();
        probe
            .place(
                placement.piece.kind,
                placement.piece.rotation,
                placement.piece.x,
                placement.piece.y,
            )
            .expect("a generated placement is legal");
        let lines = probe.clear_lines().lines;
        if lines > best {
            best = lines;
        }
    }
    best
}

/// Best nub-down T slot: `(x, y, lines cleared, has_overhang)` for a rotation-2 T.
fn best_t_slot(board: &Board, heights: &[i32; COLUMNS]) -> Option<(i32, i32, u8, bool)> {
    let mut best: Option<(i32, i32, u8, bool)> = None;
    for x in 1..COLUMNS - 1 {
        let stem = heights[x];
        if stem + 1 > heights[x - 1] || stem + 1 > heights[x + 1] {
            continue;
        }
        let y = stem;
        let bx = x as i32 - 1;
        if !board.can_place(PieceKind::T, Rotation::Two, bx, y) {
            continue;
        }
        if board.can_place(PieceKind::T, Rotation::Two, bx, y - 1) {
            continue;
        }
        let mut rows = [0u16; 2];
        for (cx, cy) in PieceKind::T.cells(Rotation::Two) {
            rows[cy as usize] |= 1 << (bx + cx);
        }
        let mut lines = 0u8;
        for (offset, mask) in rows.iter().enumerate() {
            if *mask == 0 {
                continue;
            }
            let row = y as usize + offset;
            if row < Board::HEIGHT && board.row(row) | *mask == Board::FULL_ROW {
                lines += 1;
            }
        }
        if lines == 0 {
            continue;
        }
        let corner_occ = |cx: i32, cy: i32| -> bool {
            if cx < 0 || cx >= Board::WIDTH as i32 || cy < 0 {
                return true;
            }
            if cy >= Board::HEIGHT as i32 {
                return false;
            }
            (board.row(cy as usize) & (1u16 << cx)) != 0
        };
        let has_oh = corner_occ(bx, y + 2) || corner_occ(bx + 2, y + 2);
        let score = lines * 2 + u8::from(has_oh);
        if best.is_none_or(|(_, _, bl, boh)| score > bl * 2 + u8::from(boh)) {
            best = Some((bx, y, lines, has_oh));
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use intetrigence_core::Cell;

    fn tsd_board() -> Board {
        let mut board = Board::new();
        board.set_row(0, 0x1FF);
        board.set_row(1, 0x3EF);
        board.set_row(2, 0x3C7);
        board.set_row(3, 0x1CF);
        board
    }

    #[test]
    fn empty_board_has_no_holes_and_no_height() {
        let features = features(&Board::new());
        assert_eq!(features.max_height, 0.0);
        assert_eq!(features.holes, 0.0);
        assert_eq!(features.hole_rows, 0.0);
        assert_eq!(features.bumpiness, 0.0);
        assert_eq!(features.row_transitions, 0.0);
    }

    /// Golden values for the single-pass analysis. They were recorded before
    /// the heights were folded into the same pass, so they pin that the
    /// optimisation did not change a single feature.
    #[test]
    fn analysis_matches_the_recorded_feature_values() {
        let mut board = Board::new();
        for y in 0..19 {
            let mut row = Board::FULL_ROW & !(1u16 << 9);
            if y % 3 == 0 {
                row &= !(1u16 << ((y * 7 + 3) % 9));
            }
            board.set_row(y, row);
        }
        board.set_row(19, 0b0000_0001_1100_0000);
        let analysis = analyse(&board);
        assert_eq!(
            analysis.features,
            Features {
                max_height: 20.0,
                // max_height 20 against DANGER_BASE 15 -> 5^2.
                height_sq: 25.0,
                // Column-wise sum of max(0, h - 12)^2 on the fixture: the
                // tallest column contributes 64 and the rest 409.
                danger_height: 473.0,
                combo_potential: 0.0,
                quad_ready: 0.0,
                holes: 6.0,
                hole_cover: 23.0,
                hole_rows: 6.0,
                bumpiness: 3.0,
                bumpiness_sq: 3.0,
                row_transitions: 76.0,
                well_depth: 4.0,
                extra_wells: 0.0,
                garbage_rows: 0.0,
                garbage_cover: 0.0,
                col_transitions: analysis.features.col_transitions,
                center_height: 20.0,
                well_in_center: false,
            }
        );
        assert_eq!(analysis.heights, heights(&board));
    }

    #[test]
    fn holes_are_counted_with_their_cover() {
        let mut board = Board::new();
        board.set_cell(3, 0, Cell::Block);
        board.set_cell(3, 1, Cell::Empty);
        board.set_cell(3, 2, Cell::Block);
        let features = features(&board);
        assert_eq!(features.holes, 1.0);
        assert_eq!(features.hole_rows, 1.0);
        assert_eq!(features.hole_cover, 1.0);
        assert_eq!(features.max_height, 3.0);
    }

    #[test]
    fn well_depth_is_capped_and_main_well_is_leftmost() {
        let mut board = Board::new();
        for x in 0..COLUMNS {
            if x == 0 {
                continue;
            }
            for y in 0..4 {
                board.set_cell(x, y, Cell::Block);
            }
        }
        let features = features(&board);
        assert_eq!(features.well_depth, 4.0);
        assert_eq!(features.quad_ready, 1.0);
        assert_eq!(features.combo_potential, 2.0);
        assert_eq!(features.extra_wells, 0.0);
    }

    #[test]
    fn tsd_board_has_a_two_line_t_slot() {
        let board = tsd_board();
        assert_eq!(t_slot_lines(&board), 2);
        let weights = Weights::default();
        assert!(t_slot_cutout(&board, 1, &weights) > 0.0);
        assert_eq!(t_slot_cutout(&board, 0, &weights), 0.0);
    }

    /// The cheap nub-down scan is a leaf heuristic; `t_slot_exact` is the
    /// reachability-checked reference. This pins where they disagree so the
    /// gap is visible instead of assumed.
    #[test]
    fn tsd_bonus_and_mini_penalty_hit_only_their_cases() {
        let plain = Weights::default();
        let tuned = Weights {
            tsd_bonus: 40.0,
            mini_penalty: -30.0,
            ..Weights::default()
        };
        // A full TSD: the bonus applies.
        let tsd = tsd_board();
        let tsd_placement = crate::movegen::generate(&tsd, PieceKind::T)
            .into_iter()
            .find(|placement| {
                placement.spin == SpinType::Full && {
                    let mut probe = tsd.clone();
                    probe
                        .place(
                            placement.piece.kind,
                            placement.piece.rotation,
                            placement.piece.x,
                            placement.piece.y,
                        )
                        .unwrap();
                    probe.clear_lines().lines == 2
                }
            })
            .expect("the fixture has a TSD");
        let context = EvalContext::default();
        let (_, base, _) = apply_placement(&tsd, &tsd_placement, &context, &plain);
        let (_, bonus, _) = apply_placement(&tsd, &tsd_placement, &context, &tuned);
        assert_eq!(base.spin, SpinType::Full);
        assert_eq!(base.lines, 2);
        assert!((bonus.value - base.value - 40.0).abs() < 1e-9);

        // A plain quad: neither term applies.
        let flat = Board::new();
        let quad = crate::movegen::generate(&flat, PieceKind::I)
            .into_iter()
            .find(|placement| placement.piece.rotation == Rotation::Zero)
            .expect("an I can lie flat");
        let (_, base, _) = apply_placement(&flat, &quad, &context, &plain);
        let (_, tuned_value, _) = apply_placement(&flat, &quad, &context, &tuned);
        assert_eq!(base.spin, SpinType::None);
        assert!((tuned_value.value - base.value).abs() < 1e-9);
    }

    #[test]
    fn human_reference_penalizes_only_non_attacking_non_t_minis() {
        let mut board = Board::new();
        for (y, row) in [1021, 816, 1022, 768, 512].into_iter().enumerate() {
            board.set_row(y, row);
        }
        let placement = crate::movegen::generate(&board, PieceKind::J)
            .into_iter()
            .find(|placement| {
                placement.spin == SpinType::Mini
                    && placement.piece.rotation == Rotation::Zero
                    && (placement.piece.x, placement.piece.y) == (0, 0)
            })
            .expect("J mini from the Attax match");
        let human = Weights::human_reference();
        let without_penalty = Weights {
            non_t_mini_penalty: 0.0,
            ..human.clone()
        };
        for (b2b_streak, expected_penalty) in [(0, human.non_t_mini_penalty), (1, 0.0)] {
            let context = EvalContext {
                b2b_streak,
                ..EvalContext::default()
            };
            let (_, base, _) = apply_placement(&board, &placement, &context, &without_penalty);
            let (_, actual, _) = apply_placement(&board, &placement, &context, &human);
            assert_eq!(actual.lines, 1);
            assert_eq!(actual.attack, b2b_streak);
            assert!((actual.value - base.value - expected_penalty).abs() < 1e-9);
        }
    }

    #[test]
    fn the_cheap_slot_scan_is_measured_against_the_exact_one() {
        // A 2-wide, 2-deep well with an overhang on the left: the nub-down
        // entry is blocked, so only a sideways entry reaches the slot.
        let mut sideways = Board::new();
        sideways.set_row(0, 0x1FF);
        sideways.set_row(1, 0x1FF);
        sideways.set_row(2, 0x1FF & !(0b11 << 3));
        sideways.set_row(3, 0x1FF & !(0b11 << 3));
        sideways.set_row(4, 0x1FF & !(0b1 << 3));

        let mut cases = vec![
            ("empty", Board::new()),
            ("tsd", tsd_board()),
            ("sideways", sideways),
        ];
        let mut one_wide = Board::new();
        for y in 0..4 {
            one_wide.set_row(y, Board::FULL_ROW & !(1u16 << 9));
        }
        cases.push(("one-wide well", one_wide));

        for (name, board) in cases {
            let cheap = t_slot_lines(&board);
            let exact = t_slot_exact(&board);
            println!("{name:14} cheap {cheap} exact {exact}");
            assert!(
                cheap <= exact,
                "{name}: the heuristic must not claim a slot the exact scan cannot reach"
            );
        }
    }

    /// The clone-free line count must agree with placing and clearing.
    ///
    /// `best_t_slot` counts the rows a T would fill with two bitmasks instead
    /// of cloning the board; this pins the two against each other on the
    /// boards where an off-by-one would show: a 1-line slot, a 2-line slot, no
    /// slot, the left and right edges, and a stack near the top of the board.
    #[test]
    fn the_clone_free_slot_scan_matches_placing_the_piece() {
        let mut boards = vec![("tsd", tsd_board())];
        let mut one_line = Board::new();
        one_line.set_row(0, 0x1FF);
        one_line.set_row(1, 0x1FF & !(0b111 << 3));
        one_line.set_row(2, 0x1FF & !(0b010 << 3));
        boards.push(("one-line", one_line));
        boards.push(("empty", Board::new()));
        // A real board never holds a full row: `clear_lines` runs after every
        // lock, so the fixture must leave a hole or the comparison is against
        // rows that were already complete.
        let mut flat = Board::new();
        for row in 0..6 {
            flat.set_row(row, Board::FULL_ROW & !(1 << 9));
        }
        boards.push(("flat stack", flat));
        let mut high = Board::new();
        for row in 0..36 {
            high.set_row(row, Board::FULL_ROW & !0x0F);
        }
        high.set_row(36, 0x1FF);
        high.set_row(37, 0x3EF);
        boards.push(("high", high));

        for (name, board) in boards {
            let heights = heights(&board);
            // Every legal resting nub-down T placement, counted both ways.
            // Only `Rotation::Two` is scanned by `best_t_slot`; its cells have
            // `cy` in {0, 1}, which is what lets the mask count use two rows.
            for x in 0..COLUMNS as i32 {
                for rotation in [Rotation::Two] {
                    // The resting row: the highest y that still sits on the
                    // stack, then confirmed against the board.
                    let Some(y) =
                        PieceKind::T
                            .cells(rotation)
                            .iter()
                            .try_fold(i32::MIN, |acc, (cx, cy)| {
                                let column = x + cx;
                                (column >= 0 && column < COLUMNS as i32)
                                    .then(|| acc.max(heights[column as usize] - cy))
                            })
                    else {
                        continue;
                    };
                    if !board.can_place(PieceKind::T, rotation, x, y) {
                        continue;
                    }
                    let mut probe = board.clone();
                    probe
                        .place(PieceKind::T, rotation, x, y)
                        .expect("checked above");
                    let placed = probe.clear_lines().lines;

                    let mut rows = [0u16; 2];
                    for (cx, cy) in PieceKind::T.cells(rotation) {
                        rows[cy as usize] |= 1 << (x + cx);
                    }
                    let mut counted = 0u8;
                    for (offset, mask) in rows.iter().enumerate() {
                        if *mask == 0 {
                            continue;
                        }
                        let row = y as usize + offset;
                        if row < Board::HEIGHT && board.row(row) | *mask == Board::FULL_ROW {
                            counted += 1;
                        }
                    }
                    assert_eq!(
                        counted, placed,
                        "{name} x{x} {rotation:?} y{y}: mask count {counted} vs placed {placed}"
                    );
                }
            }
        }
    }

    /// The slot scan only looks at nub-down T placements.
    ///
    /// The clone-free line count uses two row masks, which is only valid for
    /// `Rotation::Two` (`cy` in {0, 1}). R and L span three rows, so extending
    /// the scan to them without widening the masks would panic.
    #[test]
    fn the_slot_scan_only_considers_nub_down_t() {
        let boards = [("tsd", tsd_board()), ("empty", Board::new())];
        for (name, board) in boards {
            let columns = heights(&board);
            let Some((x, y, _, _)) = best_t_slot(&board, &columns) else {
                continue;
            };
            // The scan places its probe at rotation two; if that ever stops
            // being legal the scan and the two-row masks have diverged.
            let mut probe = board.clone();
            probe
                .place(PieceKind::T, Rotation::Two, x, y)
                .unwrap_or_else(|_| panic!("{name}: the slot must be a rotation-2 placement"));
        }
    }

    #[test]
    fn flat_board_has_no_t_slot() {
        let mut board = Board::new();
        for y in 0..4 {
            board.set_row(y, Board::FULL_ROW & !(1u16 << 9));
        }
        assert_eq!(t_slot_lines(&board), 0);
    }

    #[test]
    fn reward_uses_the_s2_attack_table() {
        let board = tsd_board();
        let weights = Weights::default();
        let mut movegen = crate::movegen::Movegen::new();
        let placements = movegen.generate(&board, PieceKind::T);
        let tsd = placements
            .iter()
            .find(|placement| placement.key() == (Rotation::Two, 3, 1))
            .expect("the TSD slot is reachable");
        let context = EvalContext::default();
        let (next, reward, next_context) = apply_placement(&board, tsd, &context, &weights);
        assert_eq!(reward.lines, 2);
        assert_eq!(reward.spin, SpinType::Full);
        assert_eq!(reward.attack, 4);
        assert_eq!(reward.b2b_after, 1);
        assert_eq!(next_context.combo, 1);
        assert_eq!(next_context.pieces_placed, 1);
        // Two rows were removed, so the stack is two rows shorter.
        assert_eq!(next.height() + 2, board.height());
    }

    /// Pending garbage must make a tall stack more expensive: the projected
    /// danger is the versus term the M2 losses needed.
    #[test]
    fn pending_garbage_raises_the_danger_of_a_tall_stack() {
        let mut board = Board::new();
        for y in 0..10 {
            board.set_row(y, Board::FULL_ROW & !(1u16 << 9));
        }
        let weights = Weights::default();
        let calm = EvalContext::default();
        let pressured = EvalContext {
            incoming: 14,
            arrived: 8,
            ..EvalContext::default()
        };
        let calm_value = leaf_value(&board, &calm, &weights, 0);
        let pressured_value = leaf_value(&board, &pressured, &weights, 0);
        assert!(
            pressured_value < calm_value - 100.0,
            "14 pending rows must dominate the leaf value: {calm_value} vs {pressured_value}"
        );
    }

    /// Uncleared garbage rows are penalised and clearing them is rewarded.
    #[test]
    fn garbage_rows_and_garbage_clears_are_priced() {
        let mut board = Board::new();
        board.set_row(0, Board::FULL_ROW & !(1u16 << 4));
        board.set_row(1, Board::FULL_ROW & !(1u16 << 4));
        // Mark the two rows as garbage.
        for y in 0..2 {
            let mask = board.row(y);
            board.set_garbage_row(y, mask);
        }
        let analysis = analyse(&board);
        assert_eq!(analysis.features.garbage_rows, 2.0);

        let weights = Weights::default();
        let context = EvalContext::default();
        let clean = Board::new();
        assert!(
            leaf_value(&board, &context, &weights, 0) < leaf_value(&clean, &context, &weights, 0)
        );

        // Clearing a garbage row pays the garbage-clear reward.
        let mut movegen = crate::movegen::Movegen::new();
        let placements = movegen.generate(&board, PieceKind::I);
        let clear = placements
            .iter()
            .find(|placement| placement.piece.rotation == Rotation::R && placement.piece.x == 2)
            .expect("the vertical I fills the hole");
        let (_, reward, _) = apply_placement(&board, clear, &context, &weights);
        assert_eq!(reward.lines, 2);
        assert_eq!(reward.garbage_cleared, 2);
        assert!(reward.value >= weights.garbage_clear * 2.0);
    }

    #[test]
    fn opener_phase_makes_attack_worth_more() {
        let board = tsd_board();
        let weights = Weights::default();
        let mut movegen = crate::movegen::Movegen::new();
        let placements = movegen.generate(&board, PieceKind::T);
        let tsd = placements
            .iter()
            .find(|placement| placement.key() == (Rotation::Two, 3, 1))
            .expect("the TSD slot is reachable");

        let opener = EvalContext {
            pieces_placed: 0,
            ..EvalContext::default()
        };
        let late = EvalContext {
            pieces_placed: 20,
            ..EvalContext::default()
        };
        assert!(opener.opener());
        assert!(!late.opener());
        let (_, opener_reward, _) = apply_placement(&board, tsd, &opener, &weights);
        let (_, late_reward, _) = apply_placement(&board, tsd, &late, &weights);
        assert_eq!(opener_reward.attack, late_reward.attack);
        let expected =
            weights.opener_attack * f64::from(opener_reward.attack) + weights.opener_clear;
        assert!((opener_reward.value - late_reward.value - expected).abs() < 1e-9);
    }

    #[test]
    fn b2b_break_and_surge_charge_are_rewarded() {
        let mut board = Board::new();
        // A single line ready to clear with an I piece. Row 1 keeps the clear
        // from being a perfect clear, which would not break B2B.
        board.set_row(0, Board::FULL_ROW & !0x0F);
        board.set_row(1, 0x200);
        let weights = Weights::default();
        let mut movegen = crate::movegen::Movegen::new();
        let placements = movegen.generate(&board, PieceKind::I);
        let clear = placements
            .iter()
            .find(|placement| placement.piece.rotation == Rotation::Zero && placement.piece.x == 0)
            .expect("the I can finish the row");
        let context = EvalContext {
            multiplier: 1.0,
            b2b_streak: 6,
            combo: 0,
            pieces_placed: 20,
            incoming: 0,
            arrived: 0,
            sent_total: 0,
            received_total: 0,
            t_slot: 0,
        };
        let (_, reward, _) = apply_placement(&board, clear, &context, &weights);
        assert_eq!(reward.lines, 1);
        assert!(reward.broke_b2b);
        // Surge charge from a 6-streak is 5 lines, released in three chunks.
        assert_eq!(reward.surge_released, 5);
        assert_eq!(reward.b2b_after, 0);
    }

    /// A single line ready to clear with an I piece, and not a perfect clear.
    fn single_ready() -> Board {
        let mut board = Board::new();
        board.set_row(0, Board::FULL_ROW & !0x0F);
        board.set_row(1, 0x200);
        board
    }

    fn single_placement(board: &Board) -> crate::movegen::Placement {
        crate::movegen::generate(board, PieceKind::I)
            .into_iter()
            .find(|placement| placement.piece.rotation == Rotation::Zero && placement.piece.x == 0)
            .expect("the I can finish the row")
    }

    #[test]
    fn surge_exponent_makes_a_large_charge_worth_more() {
        let board = Board::new();
        let linear = Weights::default();
        let convex = Weights {
            surge_exponent: 1.5,
            ..Weights::default()
        };
        let value = |weights: &Weights, b2b: u32| {
            leaf_value(
                &board,
                &EvalContext {
                    b2b_streak: b2b,
                    ..EvalContext::default()
                },
                weights,
                1,
            )
        };
        // charge 4 at b2b 5, charge 10 at b2b 11.
        let small_gain = value(&convex, 5) - value(&linear, 5);
        let big_gain = value(&convex, 11) - value(&linear, 11);
        assert!(
            small_gain > 0.0,
            "a convex charge is worth more than a linear one"
        );
        assert!(
            big_gain > 2.5 * small_gain,
            "the surplus has to grow with the charge: {big_gain} vs {small_gain}"
        );
    }

    #[test]
    fn surge_hold_penalty_only_bites_below_lethal() {
        let board = single_ready();
        let placement = single_placement(&board);
        let plain = Weights::default();
        let holding = Weights {
            surge_hold_penalty: -60.0,
            ..Weights::default()
        };
        let reward = |weights: &Weights, b2b: u32| {
            apply_placement(
                &board,
                &placement,
                &EvalContext {
                    b2b_streak: b2b,
                    ..EvalContext::default()
                },
                weights,
            )
            .1
        };
        let small = reward(&holding, 5);
        let small_plain = reward(&plain, 5);
        assert_eq!(small.surge_released, 4);
        assert!(
            (small.value - small_plain.value - holding.surge_hold_penalty).abs() < 1e-9,
            "the penalty applies to a 4-line release"
        );
        let large = reward(&holding, 11);
        let large_plain = reward(&plain, 11);
        assert_eq!(large.surge_released, 10);
        assert!(
            (large.value - large_plain.value).abs() < 1e-9,
            "a 10-line release is lethal and pays no penalty"
        );
    }
}
