//! Match harness: fixed seeds × both sheets, replay verification and summary.
//!
//! M0 acceptance (PLAN.md §5): ten games against attax with fixed seeds, both
//! sheets, every game replay-verified, and an audit log per game. The opponent
//! on our side is configurable: the M0 baseline stand-in (`crate::baseline`) or
//! the real search (`crate::bot_agent`). The summary records which one ran.

use std::collections::{BTreeMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use intetrigence_bot::SearchConfig;
use intetrigence_tbp::HostConfig;
use serde::{Deserialize, Serialize};

use crate::agent::Agent;
use crate::audit::{GameAudit, wilson_interval};
use crate::baseline::BaselineBot;
use crate::engine::{Profile, Sheet};
use crate::referee::{RoundConfig, run_round};
use crate::replay::{ReplayRecord, VerifyReport, read_replay, verify_replay, write_replay};
use crate::tbp_agent::{TbpAgent, TbpAgentConfig};

#[derive(Clone, Debug)]
pub struct AttaxConfig {
    pub dir: PathBuf,
    pub bun: String,
    pub commit: Option<String>,
    pub bun_version: Option<String>,
    /// attax's TBP grid rows. `0` auto-detects from
    /// `<dir>/src/ai/bot/movegen.ts` (`ROWS = N`); upstream `7b38f51` is 20,
    /// the vision patch sets 40.
    pub visible_rows: u32,
    /// SHA-256 of the compatibility patch applied to attax (if any).
    pub patch_sha256: Option<String>,
    /// Attax's movegen has no 180-degree rotation; the referee must not
    /// treat a 180-only placement as a legal move for it.
    pub supports_180: bool,
    /// Extra environment variables for the attax process (for example
    /// `ATTAX_TBP_LOG` or `ATTAX_TBP_BOARD_LOG`).
    pub env: Vec<(String, String)>,
    pub timeout: Duration,
}

impl AttaxConfig {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            bun: "bun".into(),
            commit: None,
            bun_version: None,
            visible_rows: 0,
            patch_sha256: None,
            supports_180: false,
            env: Vec::new(),
            timeout: Duration::from_secs(30),
        }
    }

    pub fn entry_point(&self) -> PathBuf {
        self.dir.join("tbp").join("attax-tbp.ts")
    }
}

/// A generic TBP opponent (CC2, clys through a TBP adapter, ...).
#[derive(Clone, Debug)]
pub struct TbpOpponentConfig {
    /// Display name recorded in the replay header and audit.
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub commit: Option<String>,
    /// Rows the bot can see (20 for attax, 40 for full-board bots).
    pub visible_rows: u32,
    /// Whether the bot's input set includes 180-degree rotations.
    pub supports_180: bool,
    pub request_window_ms: Option<u64>,
    /// Delay before each `suggest` (budget for continuously-searching bots).
    pub suggest_delay_ms: u64,
    /// Retry an empty `suggest` for this long (CC2 race).
    pub retry_empty_suggest_ms: u64,
    pub timeout: Duration,
}

impl TbpOpponentConfig {
    pub fn new(name: impl Into<String>, program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            name: name.into(),
            program: program.into(),
            args,
            cwd: None,
            env: Vec::new(),
            commit: None,
            visible_rows: 40,
            // CC2, clys and attax do not have 180-degree rotation; an
            // unknown TBP bot is treated conservatively.
            supports_180: false,
            request_window_ms: None,
            suggest_delay_ms: 0,
            retry_empty_suggest_ms: 0,
            timeout: Duration::from_secs(30),
        }
    }

    pub(crate) fn host_config(&self) -> HostConfig {
        let mut config = HostConfig::new(self.program.clone(), self.args.clone());
        config.cwd = self.cwd.clone();
        config.env = self.env.clone();
        config.timeout = self.timeout;
        config
    }
}

/// Which bot plays slot 0 (intetrigence).
#[derive(Clone, Debug)]
pub enum BotChoice {
    /// The M0 in-process stand-in (plumbing tests).
    Baseline,
    /// The real anytime search from `crates/bot`.
    Search(Box<SearchConfig>),
    /// Human-reference advisor: Honey Cup / Stray Cannon openers, PC solver,
    /// 7-piece DPC, and midgame template & donation search.
    Human(Box<SearchConfig>),
}

#[derive(Clone, Debug)]
pub struct MatchConfig {
    pub seeds: Vec<u64>,
    pub sheets: Vec<Sheet>,
    pub turn_cap: u32,
    pub frames_per_turn: u64,
    pub out_dir: PathBuf,
    pub attax: Option<AttaxConfig>,
    /// Generic TBP opponent (takes precedence over `attax` when set).
    pub tbp_opponent: Option<TbpOpponentConfig>,
    pub started_at: String,
    /// Provenance string recorded in every replay header.
    pub rules: String,
    pub protocol: String,
    /// Slot 0 bot.
    /// Slot 0 bot.
    pub bot: BotChoice,
    /// Match profile (protocol v1.11 §1.3).
    pub profile: Profile,
    /// Run both slots with the in-process search (self-play diagnostic).
    pub self_play: bool,
    /// Reuse already verified `(seed, sheet)` games in `out_dir` (protocol
    /// v1.18 §1.4). Only valid with the same build and seeds.
    pub resume: bool,
    /// Notes written into the summary. Set per match so the M0 plumbing run and
    /// the M2 real-bot run cannot inherit each other's wording.
    pub notes: Vec<String>,
    /// Weight overrides applied to the search, recorded in the replay header.
    pub weights_note: Vec<String>,
    /// Run each `(seed, sheet)` this many times (`--repeat`). The repeat index
    /// is recorded in the audit and the game summary; used to measure the
    /// anytime search's non-determinism.
    pub repeat: u32,
    /// Deterministic search (fixed schedule, no wall-clock deadline). The
    /// official round uses this; the replay header and the summary record it.
    pub deterministic: bool,
    /// Build commit recorded in every replay header. Captured once at the
    /// start of the match: the repository HEAD can move while a long match is
    /// running, and the recorded commit must be the binary's build, not the
    /// HEAD at the time of each game.
    pub build_commit: Option<String>,
}

impl MatchConfig {
    pub fn new(out_dir: impl Into<PathBuf>) -> Self {
        Self {
            seeds: vec![1001, 1002, 1003, 1004, 1005],
            sheets: Sheet::ALL.to_vec(),
            turn_cap: 1000,
            frames_per_turn: 12,
            out_dir: out_dir.into(),
            attax: None,
            tbp_opponent: None,
            started_at: now_stamp(),
            rules: version_string("docs/s2-spec.md", "v1.3.25"),
            protocol: version_string("docs/s2-referee-protocol.md", "v1.9"),
            bot: BotChoice::Baseline,
            profile: Profile::Official,
            self_play: false,
            resume: false,
            notes: vec!["The intetrigence side is the bot recorded in each replay header.".into()],
            weights_note: Vec::new(),
            repeat: 1,
            deterministic: false,
            build_commit: None,
        }
    }
}

/// Parses `key=value[,key=value]` weight overrides.
pub fn parse_weight_overrides(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut overrides = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (key, value) = part
            .split_once('=')
            .ok_or_else(|| format!("weight override `{part}` needs key=value"))?;
        overrides.push((key.trim().to_string(), value.trim().to_string()));
    }
    Ok(overrides)
}

/// Applies weight overrides to `Weights`. Unknown keys are rejected; the
/// defaults are untouched when the list is empty (bit-identical behaviour).
pub fn apply_weight_overrides(
    weights: &mut intetrigence_bot::Weights,
    overrides: &[(String, String)],
) -> Result<(), String> {
    for (key, value) in overrides {
        let number = |value: &str| -> Result<f64, String> {
            value
                .parse::<f64>()
                .map_err(|error| format!("weight `{key}`: {error}"))
        };
        match key.as_str() {
            "max_height" => weights.max_height = number(value)?,
            "height_sq" => weights.height_sq = number(value)?,
            "holes" => weights.holes = number(value)?,
            "hole_cover" => weights.hole_cover = number(value)?,
            "hole_rows" => weights.hole_rows = number(value)?,
            "bumpiness" => weights.bumpiness = number(value)?,
            "bumpiness_sq" => weights.bumpiness_sq = number(value)?,
            "row_transitions" => weights.row_transitions = number(value)?,
            "well_depth" => weights.well_depth = number(value)?,
            "extra_wells" => weights.extra_wells = number(value)?,
            "danger_projected" => weights.danger_projected = number(value)?,
            "garbage_rows" => weights.garbage_rows = number(value)?,
            "attack" => weights.attack = number(value)?,
            "perfect_clear" => weights.perfect_clear = number(value)?,
            "b2b_break" => weights.b2b_break = number(value)?,
            "wasted_t" => weights.wasted_t = number(value)?,
            "surge_charge" => weights.surge_charge = number(value)?,
            "combo" => weights.combo = number(value)?,
            "opener_attack" => weights.opener_attack = number(value)?,
            "garbage_clear" => weights.garbage_clear = number(value)?,
            "incoming" => weights.incoming = number(value)?,
            "softdrop" => weights.softdrop = number(value)?,
            "discount" => weights.discount = number(value)?,
            "surge_exponent" => weights.surge_exponent = number(value)?,
            "surge_hold_penalty" => weights.surge_hold_penalty = number(value)?,
            "survival_line" => weights.survival_line = number(value)?,
            "danger_height" => weights.danger_height = number(value)?,
            "quad_ready" => weights.quad_ready = number(value)?,
            "defense" => weights.defense = number(value)?,
            "opener_clear" => weights.opener_clear = number(value)?,
            "combo_state" => weights.combo_state = number(value)?,
            "combo_potential" => weights.combo_potential = number(value)?,
            "race" => weights.race = number(value)?,
            "tsd_bonus" => weights.tsd_bonus = number(value)?,
            "mini_penalty" => weights.mini_penalty = number(value)?,
            "risk_base" => weights.risk_base = number(value)?,
            "risk_span" => weights.risk_span = number(value)?,
            "risk_floor" => weights.risk_floor = number(value)?,
            "survival" => {
                weights.survival = match value.as_str() {
                    "1" | "true" | "yes" => true,
                    "0" | "false" | "no" => false,
                    other => return Err(format!("weight `survival`: bad bool `{other}`")),
                }
            }
            other => return Err(format!("unknown weight `{other}`")),
        }
    }
    Ok(())
}

/// Reads attax's board rows from its movegen source. Falls back to 20 (the
/// upstream `7b38f51` value) when the file is missing or unparseable.
pub fn detect_attax_visible_rows(dir: &Path) -> u32 {
    let path = dir.join("src").join("ai").join("bot").join("movegen.ts");
    if let Ok(text) = std::fs::read_to_string(path) {
        for line in text.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("export const ROWS =") {
                let value = rest.trim().trim_end_matches(';').trim();
                if let Ok(rows) = value.parse::<u32>() {
                    return rows;
                }
            }
        }
    }
    20
}

/// Repository root of the checkout from which the command was invoked.
pub fn repo_root() -> PathBuf {
    let current = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    git_output(&current, &["rev-parse", "--show-toplevel"])
        .map(PathBuf::from)
        .unwrap_or(current)
}

fn git_output(root: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// `docs/...@vX.Y.Z+<short head>[-dirty]`.
///
/// The commit suffix is the snapshot the run used, so
/// `git show <commit>:<path>` restores the exact document. `-dirty` marks an
/// uncommitted edit of that document.
pub fn version_string(path: &str, version: &str) -> String {
    let root = repo_root();
    let head = git_output(&root, &["rev-parse", "--short", "HEAD"]);
    let dirty = git_output(&root, &["status", "--porcelain", "--", path])
        .map(|status| !status.is_empty())
        .unwrap_or(false);
    match head {
        Some(head) if !head.is_empty() => {
            let suffix = if dirty { "-dirty" } else { "" };
            format!("{path}@{version}+{head}{suffix}")
        }
        _ => format!("{path}@{version}"),
    }
}

/// Short HEAD of this checkout, recorded as the bot's commit.
pub fn git_short_head() -> Option<String> {
    git_output(&repo_root(), &["rev-parse", "--short", "HEAD"])
}

pub fn now_stamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format!("unix:{seconds}")
}

/// Per-game search statistics (protocol v1.31 §8.4.1).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SearchGameSummary {
    pub turns: u32,
    pub fallback_turns: u32,
    #[serde(default)]
    pub aborted_turns: u32,
    /// Depth of the completed iteration on aborted turns (depth -> count).
    #[serde(default)]
    pub aborted_depth_histogram: BTreeMap<u32, u32>,
    #[serde(default)]
    pub depth_median: Option<f64>,
    #[serde(default)]
    pub depth_p95: Option<f64>,
    #[serde(default)]
    pub depth_max: Option<u32>,
    #[serde(default)]
    pub width_median: Option<f64>,
    #[serde(default)]
    pub width_p95: Option<f64>,
    #[serde(default)]
    pub width_max: Option<u32>,
    #[serde(default)]
    pub nodes_median: Option<f64>,
    #[serde(default)]
    pub nodes_p95: Option<f64>,
    #[serde(default)]
    pub nodes_max: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GameSummary {
    pub seed: u64,
    pub sheet: String,
    pub winner: Option<u8>,
    pub reason: String,
    /// `vision` | `other` | `unknown` for Forfeit results.
    pub forfeit_cause: Option<String>,
    pub turns: u32,
    #[serde(default)]
    pub surge_released: [u32; 2],
    #[serde(default)]
    pub max_b2b_streak: [u32; 2],
    #[serde(default)]
    pub turns_with_b2b_ge_4: [u32; 2],
    pub verified: bool,
    pub verify_mismatches: usize,
    /// Placements accepted only under the alternate I 90-degree kick order.
    #[serde(default)]
    pub kick_union_only: u32,
    pub think_median_ms: [f64; 2],
    pub think_p95_ms: [f64; 2],
    #[serde(default)]
    pub think_p99_ms: [f64; 2],
    #[serde(default)]
    pub think_max_ms: [f64; 2],
    pub first_choice_rate: [f64; 2],
    pub spin_match_rate: [f64; 2],
    pub attack_match_rate: [f64; 2],
    pub attack_per_piece: [f64; 2],
    pub spin_mismatches: [u32; 2],
    pub attack_mismatches_same_spin: [u32; 2],
    pub think_over_budget: [u32; 2],
    #[serde(default)]
    pub think_over_100ms: [u32; 2],
    pub sent_total: [u32; 2],
    pub received_total: [u32; 2],
    pub attack_total: [u32; 2],
    pub pieces_placed: [u32; 2],
    pub start_resends: usize,
    pub cells_above_row20: bool,
    pub queue_invariant_violations: u64,
    pub replay: String,
    /// Per-slot search statistics (protocol v1.31 §8.4.1).
    #[serde(default)]
    pub search: [SearchGameSummary; 2],
    /// `sent_total - received_total` per slot (net damage).
    #[serde(default)]
    pub net_damage: [i64; 2],
    /// Final board height per slot.
    #[serde(default)]
    pub final_height: [u32; 2],
    /// Lines cleared in the opener phase (first 14 placements) per slot.
    #[serde(default)]
    pub opener_lines: [u32; 2],
    /// Total lines cleared per slot.
    #[serde(default)]
    pub lines_cleared: [u32; 2],
    /// Placements with a non-none spin label per slot.
    #[serde(default)]
    pub spin_placements: [u32; 2],
    /// Garbage burst profile per slot.
    #[serde(default)]
    pub burst: [crate::replay::BurstProfile; 2],
    /// Loss type when intetrigence lost: `collapse` (final height >= 14),
    /// `pending` (net damage <= -20) or `race` (otherwise).
    #[serde(default)]
    pub loss_type: Option<String>,
    /// Repeat index (`--repeat`; 0 for a single run).
    #[serde(default)]
    pub repeat: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttaxSummary {
    pub info_name: String,
    pub info_version: String,
    pub commit: Option<String>,
    pub bun_version: Option<String>,
    pub command_line: String,
}

/// Match-level audit totals for one bot. The final report must separate spin
/// label mismatches from same-spin attack mismatches (protocol v1.3 §8.4).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BotAggregate {
    pub slot: u8,
    pub name: String,
    /// Build commit recorded in the replay header (captured once per match).
    #[serde(default)]
    pub commit: Option<String>,
    /// Content hash of the sources that produced the bot (header).
    #[serde(default)]
    pub build_id: Option<String>,
    /// Worker threads the bot was allowed to use (search bots only).
    #[serde(default)]
    pub threads: Option<u32>,
    /// Delay between `start` and the first `suggest` (external TBP bots).
    #[serde(default)]
    pub suggest_delay_ms: Option<u64>,
    /// How long an empty `suggest` is retried (external TBP bots).
    #[serde(default)]
    pub retry_empty_suggest_ms: Option<u64>,
    pub placements: u32,
    pub spin_checked: u32,
    pub spin_mismatches: u32,
    pub attack_checked: u32,
    pub attack_mismatches: u32,
    pub attack_mismatches_same_spin: u32,
    pub think_over_budget: u32,
    #[serde(default)]
    pub think_over_100ms: u32,
    pub attack_per_piece: f64,
    pub received_per_game: f64,
    pub visible_rows: u32,
    /// Mean over games of the per-game mean board height.
    pub mean_height: f64,
    /// Mean over games of the per-game max board height.
    pub max_height: f64,
    /// Search turns with a reported depth/width (protocol v1.31 §8.4.1).
    #[serde(default)]
    pub search_turns: u32,
    #[serde(default)]
    pub fallback_turns: u32,
    #[serde(default)]
    pub fallback_rate: f64,
    #[serde(default)]
    pub aborted_turns: u32,
    #[serde(default)]
    pub aborted_rate: f64,
    /// Merged aborted-turn depth histogram (depth -> count).
    #[serde(default)]
    pub aborted_depth_histogram: BTreeMap<u32, u32>,
    /// Median think time across games.
    #[serde(default)]
    pub think_median_ms: f64,
    /// Maximum per-game p95 think time.
    #[serde(default)]
    pub think_p95_max: f64,
    /// Maximum per-game p99 think time.
    #[serde(default)]
    pub think_p99_max: f64,
    /// Maximum per-game think time.
    #[serde(default)]
    pub think_max: f64,
    #[serde(default)]
    pub depth_median: Option<f64>,
    #[serde(default)]
    pub depth_p95: Option<f64>,
    #[serde(default)]
    pub depth_max: Option<u32>,
    #[serde(default)]
    pub width_median: Option<f64>,
    #[serde(default)]
    pub width_p95: Option<f64>,
    #[serde(default)]
    pub width_max: Option<u32>,
    #[serde(default)]
    pub nodes_median: Option<f64>,
    #[serde(default)]
    pub nodes_p95: Option<f64>,
    #[serde(default)]
    pub nodes_max: Option<u64>,
    /// Mean `sent_total - received_total` per game.
    #[serde(default)]
    pub net_damage_per_game: f64,
    /// Games with negative net damage.
    #[serde(default)]
    pub negative_net_games: u32,
    /// Games that ended before turn 100 with a final height >= 14.
    #[serde(default)]
    pub collapses: u32,
    /// Mean opener-phase lines (first 14 placements) per game.
    #[serde(default)]
    pub opener_lines_per_game: f64,
    /// Maximum rows received in one turn.
    #[serde(default)]
    pub max_burst_1: u32,
    /// Maximum rows received in five consecutive turns.
    #[serde(default)]
    pub max_burst_5: u32,
    /// Five-turn windows exceeding the stack capacity.
    #[serde(default)]
    pub burst_over_capacity: u32,
    /// Attack per cleared line.
    #[serde(default)]
    pub attack_per_line: f64,
    /// Share of placements with a non-none spin label.
    #[serde(default)]
    pub spin_rate: f64,
    /// Intetrigence losses by type (slot 0 only).
    #[serde(default)]
    pub collapse_losses: u32,
    #[serde(default)]
    pub pending_losses: u32,
    #[serde(default)]
    pub race_losses: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MatchSummary {
    pub schema: String,
    pub started_at: String,
    /// Match profile (protocol v1.11 §1.3); only `official` is usable for
    /// final claims.
    pub profile: String,
    pub games: Vec<GameSummary>,
    pub wins: u32,
    pub losses: u32,
    /// TurnCap games (no winner decided).
    #[serde(default)]
    pub unresolved: u32,
    /// Forfeit games (no contest; no winner recorded).
    #[serde(default)]
    pub no_contest: u32,
    /// Stuck top-outs (no legal placement, not block-out).
    #[serde(default)]
    pub stuck: u32,
    pub forfeits: u32,
    /// Win/loss breakdown (protocol v1.8 §7.1).
    pub wins_topout: u32,
    #[serde(default)]
    pub wins_turncap: u32,
    #[serde(default)]
    pub losses_turncap: u32,
    pub wins_forfeit_vision: u32,
    pub wins_forfeit_other: u32,
    #[serde(default)]
    pub forfeit_vision: u32,
    #[serde(default)]
    pub forfeit_other: u32,
    #[serde(default)]
    pub forfeit_unknown: u32,
    pub losses_topout: u32,
    pub losses_forfeit: u32,
    pub turncap: u32,
    /// Placements accepted only under the alternate I 90-degree kick order.
    #[serde(default)]
    pub kick_union_only: u32,
    #[serde(default)]
    pub surge_released: [u32; 2],
    #[serde(default)]
    pub max_b2b_streak: [u32; 2],
    #[serde(default)]
    pub turns_with_b2b_ge_4: [u32; 2],
    pub win_rate: f64,
    pub wilson_low: f64,
    pub wilson_high: f64,
    pub verified: u32,
    pub verify_failures: u32,
    /// Games reused from a previous interrupted run (protocol v1.18 §1.4).
    #[serde(default)]
    pub resumed_games: u32,
    /// Search schedule recorded for the match (depth/width/threads).
    #[serde(default)]
    pub depth: u32,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub threads: u32,
    /// Deterministic search mode (fixed schedule, no wall-clock deadline).
    #[serde(default)]
    pub deterministic: bool,
    /// Load warning (e.g. over-100 ms moves in deterministic mode).
    #[serde(default)]
    pub load_note: Option<String>,
    /// Content hash of the sources the binary was built from (`crate::BUILD_ID`).
    /// `git HEAD` only records the checkout; this records the code that played.
    #[serde(default)]
    pub build_id: String,
    /// The running binary's path, size and mtime.
    #[serde(default)]
    pub binary: String,
    /// Every game has replay + audit + opponent decision log (v1.21 §8.3.1).
    #[serde(default)]
    pub measurement_complete: bool,
    /// SHA-256 of the attax compatibility patch applied for this match.
    #[serde(default)]
    pub attax_patch_sha256: Option<String>,
    pub attax: Option<AttaxSummary>,
    pub bots: [BotAggregate; 2],
    pub notes: Vec<String>,
}

fn ratio(numerator: u32, denominator: u32) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        (f64::from(numerator) / f64::from(denominator) * 1000.0).round() / 1000.0
    }
}

fn rate(matches: u32, checked: u32) -> f64 {
    if checked == 0 {
        0.0
    } else {
        (matches as f64 / checked as f64 * 1000.0).round() / 1000.0
    }
}

fn spin_rate(audit: &GameAudit, slot: usize) -> f64 {
    let scoring = &audit.scoring[slot];
    rate(scoring.spin_matches, scoring.spin_checked)
}

fn attack_rate(audit: &GameAudit, slot: usize) -> f64 {
    let scoring = &audit.scoring[slot];
    rate(scoring.attack_matches, scoring.attack_checked)
}

fn percentile(values: &[f64], p: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let index = ((sorted.len() - 1) as f64 * p / 100.0).round() as usize;
    Some(sorted[index])
}

fn median(values: &[f64]) -> Option<f64> {
    percentile(values, 50.0)
}

fn max_f64(values: &[f64]) -> Option<f64> {
    values.iter().cloned().fold(None, |acc, value| {
        Some(acc.map_or(value, |a: f64| a.max(value)))
    })
}

fn search_game_summary(turns: &[crate::audit::SearchTurn]) -> SearchGameSummary {
    let depths: Vec<f64> = turns
        .iter()
        .filter_map(|turn| turn.depth.map(f64::from))
        .collect();
    let widths: Vec<f64> = turns
        .iter()
        .filter_map(|turn| turn.width.map(f64::from))
        .collect();
    let nodes: Vec<f64> = turns
        .iter()
        .filter_map(|turn| turn.nodes.map(|nodes| nodes as f64))
        .collect();
    SearchGameSummary {
        turns: turns.len() as u32,
        fallback_turns: turns.iter().filter(|turn| turn.fallback).count() as u32,
        aborted_turns: turns.iter().filter(|turn| turn.aborted).count() as u32,
        aborted_depth_histogram: turns
            .iter()
            .filter(|turn| turn.aborted)
            .filter_map(|turn| turn.depth)
            .fold(BTreeMap::new(), |mut histogram, depth| {
                *histogram.entry(depth).or_insert(0) += 1;
                histogram
            }),
        depth_median: median(&depths),
        depth_p95: percentile(&depths, 95.0),
        depth_max: max_f64(&depths).map(|value| value as u32),
        width_median: median(&widths),
        width_p95: percentile(&widths, 95.0),
        width_max: max_f64(&widths).map(|value| value as u32),
        nodes_median: median(&nodes),
        nodes_p95: percentile(&nodes, 95.0),
        nodes_max: max_f64(&nodes).map(|value| value as u64),
    }
}

struct SearchAggregate {
    turns: u32,
    fallback_turns: u32,
    fallback_rate: f64,
    depth_median: Option<f64>,
    depth_p95: Option<f64>,
    depth_max: Option<u32>,
    width_median: Option<f64>,
    width_p95: Option<f64>,
    width_max: Option<u32>,
    nodes_median: Option<f64>,
    nodes_p95: Option<f64>,
    nodes_max: Option<u64>,
}

fn search_aggregate(audits: &[GameAudit], slot: usize) -> SearchAggregate {
    let turns: Vec<&crate::audit::SearchTurn> = audits
        .iter()
        .flat_map(|audit| audit.search[slot].iter())
        .collect();
    let depths: Vec<f64> = turns
        .iter()
        .filter_map(|turn| turn.depth.map(f64::from))
        .collect();
    let widths: Vec<f64> = turns
        .iter()
        .filter_map(|turn| turn.width.map(f64::from))
        .collect();
    let nodes: Vec<f64> = turns
        .iter()
        .filter_map(|turn| turn.nodes.map(|nodes| nodes as f64))
        .collect();
    let fallback_turns = turns.iter().filter(|turn| turn.fallback).count() as u32;
    SearchAggregate {
        turns: turns.len() as u32,
        fallback_turns,
        fallback_rate: ratio(fallback_turns, turns.len() as u32),
        depth_median: median(&depths),
        depth_p95: percentile(&depths, 95.0),
        depth_max: max_f64(&depths).map(|value| value as u32),
        width_median: median(&widths),
        width_p95: percentile(&widths, 95.0),
        width_max: max_f64(&widths).map(|value| value as u32),
        nodes_median: median(&nodes),
        nodes_p95: percentile(&nodes, 95.0),
        nodes_max: max_f64(&nodes).map(|value| value as u64),
    }
}

fn game_summary(audit: &GameAudit) -> GameSummary {
    GameSummary {
        seed: audit.seed,
        sheet: audit.sheet.clone(),
        winner: audit.winner,
        reason: audit.reason.clone(),
        forfeit_cause: audit.forfeit_cause.map(|cause| cause.as_str().to_string()),
        turns: audit.turns,
        surge_released: audit.surge_released,
        max_b2b_streak: audit.max_b2b_streak,
        turns_with_b2b_ge_4: audit.turns_with_b2b_ge_4,
        verified: audit.verify.ok,
        verify_mismatches: audit.verify.mismatches.len(),
        kick_union_only: audit.kick_union_only,
        think_median_ms: [audit.think[0].median_ms, audit.think[1].median_ms],
        think_p95_ms: [audit.think[0].p95_ms, audit.think[1].p95_ms],
        think_p99_ms: [audit.think[0].p99_ms, audit.think[1].p99_ms],
        think_max_ms: [audit.think[0].max_ms, audit.think[1].max_ms],
        first_choice_rate: [audit.first_choice[0].rate, audit.first_choice[1].rate],
        spin_match_rate: [spin_rate(audit, 0), spin_rate(audit, 1)],
        attack_match_rate: [attack_rate(audit, 0), attack_rate(audit, 1)],
        attack_per_piece: [
            ratio(audit.totals[0].attack_total, audit.totals[0].pieces_placed),
            ratio(audit.totals[1].attack_total, audit.totals[1].pieces_placed),
        ],
        spin_mismatches: [
            audit.scoring[0].spin_mismatches,
            audit.scoring[1].spin_mismatches,
        ],
        attack_mismatches_same_spin: [
            audit.scoring[0].attack_mismatches_same_spin,
            audit.scoring[1].attack_mismatches_same_spin,
        ],
        think_over_budget: [audit.think[0].over_budget, audit.think[1].over_budget],
        think_over_100ms: [audit.think[0].over_100ms, audit.think[1].over_100ms],
        sent_total: [audit.totals[0].sent_total, audit.totals[1].sent_total],
        received_total: [
            audit.totals[0].received_total,
            audit.totals[1].received_total,
        ],
        attack_total: [audit.totals[0].attack_total, audit.totals[1].attack_total],
        pieces_placed: [audit.totals[0].pieces_placed, audit.totals[1].pieces_placed],
        start_resends: audit.start_resends.len(),
        cells_above_row20: audit
            .attax
            .as_ref()
            .map(|attax| attax.cells_above_row20)
            .unwrap_or(false),
        queue_invariant_violations: audit.queue_invariant_violations,
        replay: audit.replay.clone(),
        search: [
            search_game_summary(&audit.search[0]),
            search_game_summary(&audit.search[1]),
        ],
        net_damage: [
            i64::from(audit.totals[0].sent_total) - i64::from(audit.totals[0].received_total),
            i64::from(audit.totals[1].sent_total) - i64::from(audit.totals[1].received_total),
        ],
        final_height: [audit.heights[0].final_height, audit.heights[1].final_height],
        opener_lines: audit.opener_lines,
        lines_cleared: [audit.totals[0].lines_cleared, audit.totals[1].lines_cleared],
        spin_placements: audit.spin_placements,
        burst: audit.verify.burst.clone(),
        repeat: audit.repeat,
        loss_type: if audit.winner == Some(1) {
            let final_height = audit.heights[0].final_height;
            let net =
                i64::from(audit.totals[0].sent_total) - i64::from(audit.totals[0].received_total);
            Some(
                if final_height >= 14 {
                    "collapse"
                } else if net <= -20 {
                    "pending"
                } else {
                    "race"
                }
                .to_string(),
            )
        } else {
            None
        },
    }
}

/// Aggregates audit records into the match summary (used by `arena report`).
pub fn summarize(audits: &[GameAudit], notes: Vec<String>) -> MatchSummary {
    let games: Vec<GameSummary> = audits.iter().map(game_summary).collect();
    let wins = games.iter().filter(|game| game.winner == Some(0)).count() as u32;
    let losses = games.iter().filter(|game| game.winner == Some(1)).count() as u32;
    let unresolved = games.iter().filter(|game| game.reason == "TurnCap").count() as u32;
    let no_contest = games.iter().filter(|game| game.reason == "Forfeit").count() as u32;
    let stuck = games.iter().filter(|game| game.reason == "Stuck").count() as u32;
    let forfeits = games.iter().filter(|game| game.reason == "Forfeit").count() as u32;
    let wins_topout = games
        .iter()
        .filter(|game| game.winner == Some(0) && game.reason == "TopOut")
        .count() as u32;
    let wins_turncap = games
        .iter()
        .filter(|game| game.winner == Some(0) && game.reason == "TurnCap")
        .count() as u32;
    let losses_turncap = games
        .iter()
        .filter(|game| game.winner == Some(1) && game.reason == "TurnCap")
        .count() as u32;
    let wins_forfeit_vision = games
        .iter()
        .filter(|game| {
            game.winner == Some(0)
                && game.reason == "Forfeit"
                && game.forfeit_cause.as_deref() == Some("vision")
        })
        .count() as u32;
    let wins_forfeit_other = games
        .iter()
        .filter(|game| {
            game.winner == Some(0)
                && game.reason == "Forfeit"
                && game.forfeit_cause.as_deref() == Some("other")
        })
        .count() as u32;
    let forfeit_vision = games
        .iter()
        .filter(|game| game.reason == "Forfeit" && game.forfeit_cause.as_deref() == Some("vision"))
        .count() as u32;
    let forfeit_other = games
        .iter()
        .filter(|game| game.reason == "Forfeit" && game.forfeit_cause.as_deref() == Some("other"))
        .count() as u32;
    let forfeit_unknown = games
        .iter()
        .filter(|game| {
            game.reason == "Forfeit"
                && !matches!(
                    game.forfeit_cause.as_deref(),
                    Some("vision") | Some("other")
                )
        })
        .count() as u32;
    let losses_topout = games
        .iter()
        .filter(|game| game.winner == Some(1) && game.reason == "TopOut")
        .count() as u32;
    let losses_forfeit = games
        .iter()
        .filter(|game| game.winner == Some(1) && game.reason == "Forfeit")
        .count() as u32;
    let turncap = games.iter().filter(|game| game.reason == "TurnCap").count() as u32;
    let verified = games.iter().filter(|game| game.verified).count() as u32;
    let (wilson_low, wilson_high) = wilson_interval(wins, games.len() as u32, 1.959_964);
    let attax = audits
        .iter()
        .find_map(|audit| audit.attax.as_ref())
        .map(|attax| AttaxSummary {
            info_name: attax.info_name.clone(),
            info_version: attax.info_version.clone(),
            commit: attax.commit.clone(),
            bun_version: attax.bun_version.clone(),
            command_line: attax.command_line.clone(),
        });
    let bots = [0usize, 1].map(|slot| {
        let search = search_aggregate(audits, slot);
        BotAggregate {
            slot: slot as u8,
            name: audits
                .first()
                .map(|audit| audit.bots[slot].name.clone())
                .unwrap_or_default(),
            commit: audits
                .first()
                .and_then(|audit| audit.bots[slot].commit.clone()),
            build_id: audits
                .first()
                .and_then(|audit| audit.bots[slot].build_id.clone()),
            threads: audits.first().and_then(|audit| audit.bots[slot].threads),
            suggest_delay_ms: audits
                .first()
                .and_then(|audit| audit.bots[slot].suggest_delay_ms),
            retry_empty_suggest_ms: audits
                .first()
                .and_then(|audit| audit.bots[slot].retry_empty_suggest_ms),
            placements: audits
                .iter()
                .map(|audit| audit.scoring[slot].placements)
                .sum(),
            spin_checked: audits
                .iter()
                .map(|audit| audit.scoring[slot].spin_checked)
                .sum(),
            spin_mismatches: audits
                .iter()
                .map(|audit| audit.scoring[slot].spin_mismatches)
                .sum(),
            attack_checked: audits
                .iter()
                .map(|audit| audit.scoring[slot].attack_checked)
                .sum(),
            attack_mismatches: audits
                .iter()
                .map(|audit| audit.scoring[slot].attack_mismatches)
                .sum(),
            attack_mismatches_same_spin: audits
                .iter()
                .map(|audit| audit.scoring[slot].attack_mismatches_same_spin)
                .sum(),
            think_over_budget: audits
                .iter()
                .map(|audit| audit.think[slot].over_budget)
                .sum(),
            think_over_100ms: audits
                .iter()
                .map(|audit| audit.think[slot].over_100ms)
                .sum(),
            attack_per_piece: ratio(
                audits
                    .iter()
                    .map(|audit| audit.totals[slot].attack_total)
                    .sum(),
                audits
                    .iter()
                    .map(|audit| audit.totals[slot].pieces_placed)
                    .sum(),
            ),
            received_per_game: if audits.is_empty() {
                0.0
            } else {
                (audits
                    .iter()
                    .map(|audit| f64::from(audit.totals[slot].received_total))
                    .sum::<f64>()
                    / audits.len() as f64
                    * 1000.0)
                    .round()
                    / 1000.0
            },
            visible_rows: audits
                .first()
                .map(|audit| audit.bots[slot].visible_rows)
                .unwrap_or(0),
            mean_height: if audits.is_empty() {
                0.0
            } else {
                (audits
                    .iter()
                    .map(|audit| audit.heights[slot].mean)
                    .sum::<f64>()
                    / audits.len() as f64
                    * 100.0)
                    .round()
                    / 100.0
            },
            max_height: if audits.is_empty() {
                0.0
            } else {
                (audits
                    .iter()
                    .map(|audit| f64::from(audit.heights[slot].max))
                    .sum::<f64>()
                    / audits.len() as f64
                    * 100.0)
                    .round()
                    / 100.0
            },
            search_turns: search.turns,
            fallback_turns: search.fallback_turns,
            fallback_rate: search.fallback_rate,
            aborted_turns: games
                .iter()
                .map(|game| game.search[slot].aborted_turns)
                .sum(),
            aborted_rate: ratio(
                games
                    .iter()
                    .map(|game| game.search[slot].aborted_turns)
                    .sum(),
                games.iter().map(|game| game.search[slot].turns).sum(),
            ),
            aborted_depth_histogram: games.iter().fold(BTreeMap::new(), |mut merged, game| {
                for (depth, count) in &game.search[slot].aborted_depth_histogram {
                    *merged.entry(*depth).or_insert(0) += count;
                }
                merged
            }),
            think_median_ms: if games.is_empty() {
                0.0
            } else {
                games
                    .iter()
                    .map(|game| game.think_median_ms[slot])
                    .sum::<f64>()
                    / games.len() as f64
            },
            think_p95_max: games
                .iter()
                .map(|game| game.think_p95_ms[slot])
                .fold(0.0f64, f64::max),
            think_p99_max: games
                .iter()
                .map(|game| game.think_p99_ms[slot])
                .fold(0.0f64, f64::max),
            think_max: games
                .iter()
                .map(|game| game.think_max_ms[slot])
                .fold(0.0f64, f64::max),
            depth_median: search.depth_median,
            depth_p95: search.depth_p95,
            depth_max: search.depth_max,
            width_median: search.width_median,
            width_p95: search.width_p95,
            width_max: search.width_max,
            nodes_median: search.nodes_median,
            nodes_p95: search.nodes_p95,
            nodes_max: search.nodes_max,
            net_damage_per_game: if games.is_empty() {
                0.0
            } else {
                games
                    .iter()
                    .map(|game| game.net_damage[slot] as f64)
                    .sum::<f64>()
                    / games.len() as f64
            },
            negative_net_games: games
                .iter()
                .filter(|game| game.net_damage[slot] < 0)
                .count() as u32,
            collapses: games
                .iter()
                .filter(|game| game.final_height[slot] >= 14 && game.turns < 100)
                .count() as u32,
            opener_lines_per_game: if games.is_empty() {
                0.0
            } else {
                games
                    .iter()
                    .map(|game| f64::from(game.opener_lines[slot]))
                    .sum::<f64>()
                    / games.len() as f64
            },
            max_burst_1: games
                .iter()
                .map(|game| game.burst[slot].max_burst_1)
                .max()
                .unwrap_or(0),
            max_burst_5: games
                .iter()
                .map(|game| game.burst[slot].max_burst_5)
                .max()
                .unwrap_or(0),
            burst_over_capacity: games
                .iter()
                .map(|game| game.burst[slot].burst_over_capacity)
                .sum(),
            attack_per_line: ratio(
                games.iter().map(|game| game.attack_total[slot]).sum(),
                games.iter().map(|game| game.lines_cleared[slot]).sum(),
            ),
            spin_rate: ratio(
                games.iter().map(|game| game.spin_placements[slot]).sum(),
                games.iter().map(|game| game.pieces_placed[slot]).sum(),
            ),
            collapse_losses: games
                .iter()
                .filter(|game| game.loss_type.as_deref() == Some("collapse"))
                .count() as u32,
            pending_losses: games
                .iter()
                .filter(|game| game.loss_type.as_deref() == Some("pending"))
                .count() as u32,
            race_losses: games
                .iter()
                .filter(|game| game.loss_type.as_deref() == Some("race"))
                .count() as u32,
        }
    });
    MatchSummary {
        schema: "intetrigence/s2-match-summary/1".into(),
        profile: audits
            .first()
            .map(|audit| audit.profile.clone())
            .unwrap_or_else(|| "official".into()),
        started_at: audits
            .first()
            .map(|audit| audit.started_at.clone())
            .unwrap_or_else(now_stamp),
        games: games.clone(),
        wins,
        losses,
        unresolved,
        no_contest,
        stuck,
        forfeits,
        wins_topout,
        wins_turncap,
        losses_turncap,
        wins_forfeit_vision,
        wins_forfeit_other,
        forfeit_vision,
        forfeit_other,
        forfeit_unknown,
        losses_topout,
        losses_forfeit,
        turncap,
        kick_union_only: games.iter().map(|game| game.kick_union_only).sum(),
        surge_released: [
            games.iter().map(|game| game.surge_released[0]).sum(),
            games.iter().map(|game| game.surge_released[1]).sum(),
        ],
        max_b2b_streak: [
            games
                .iter()
                .map(|game| game.max_b2b_streak[0])
                .max()
                .unwrap_or(0),
            games
                .iter()
                .map(|game| game.max_b2b_streak[1])
                .max()
                .unwrap_or(0),
        ],
        turns_with_b2b_ge_4: [
            games.iter().map(|game| game.turns_with_b2b_ge_4[0]).sum(),
            games.iter().map(|game| game.turns_with_b2b_ge_4[1]).sum(),
        ],
        win_rate: rate(wins, games.len() as u32),
        wilson_low: (wilson_low * 10000.0).round() / 10000.0,
        wilson_high: (wilson_high * 10000.0).round() / 10000.0,
        verified,
        verify_failures: games.len() as u32 - verified,
        resumed_games: 0,
        depth: 0,
        width: 0,
        threads: 0,
        deterministic: false,
        load_note: None,
        build_id: crate::BUILD_ID.into(),
        binary: crate::binary_info(),
        measurement_complete: false,
        attax_patch_sha256: None,
        attax,
        bots,
        notes,
    }
}

impl MatchSummary {
    pub fn write(&self, out_dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(out_dir)?;
        let json = serde_json::to_string_pretty(self)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        std::fs::write(out_dir.join("summary.json"), json)?;
        std::fs::write(out_dir.join("summary.md"), self.to_markdown())?;
        Ok(())
    }

    pub fn to_markdown(&self) -> String {
        let mut text = String::new();
        text.push_str("# S2 match summary\n\n");
        text.push_str(&format!("- games: {}\n", self.games.len()));
        text.push_str(&format!(
            "- build id: `{}`; binary: `{}`\n",
            self.build_id, self.binary
        ));
        if let Some(peer) = self.bots.get(1) {
            text.push_str(&format!(
                "- opponent: {} (commit {}, build id {}, visible rows {}, threads {}, suggest delay {} ms, empty-suggest retry {} ms)\n",
                peer.name,
                peer.commit.as_deref().unwrap_or("unknown"),
                peer.build_id.as_deref().unwrap_or("unknown"),
                peer.visible_rows,
                peer.threads
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "n/a".into()),
                peer.suggest_delay_ms
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "n/a".into()),
                peer.retry_empty_suggest_ms
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "n/a".into()),
            ));
        }
        text.push_str(&format!(
            "- intetrigence wins / losses / unresolved / no-contest: {} / {} / {} / {}\n",
            self.wins, self.losses, self.unresolved, self.no_contest
        ));
        text.push_str(&format!(
            "- win rate: {:.1}% (Wilson 95% CI {:.1}%..{:.1}%)\n",
            self.win_rate * 100.0,
            self.wilson_low * 100.0,
            self.wilson_high * 100.0
        ));
        text.push_str(&format!(
            "- replay verified: {}/{} (failures: {})\n",
            self.verified,
            self.games.len(),
            self.verify_failures
        ));
        text.push_str(&format!(
            "- win breakdown: TopOut {}, forfeit-vision {}, forfeit-other {}; losses: TopOut {}, forfeit {}; turn-cap games {}\n",
            self.wins_topout,
            self.wins_forfeit_vision,
            self.wins_forfeit_other,
            self.losses_topout,
            self.losses_forfeit,
            self.turncap,
        ));
        if let Some(attax) = &self.attax {
            text.push_str(&format!(
                "- attax: {} {} commit {} bun {}\n",
                attax.info_name,
                attax.info_version,
                attax.commit.as_deref().unwrap_or("unknown"),
                attax.bun_version.as_deref().unwrap_or("unknown")
            ));
            text.push_str(&format!("- attax command: `{}`\n", attax.command_line));
        }
        text.push_str("\n## Games\n\n");
        text.push_str(
            "| seed | sheet | winner | reason | forfeit cause | turns | verified | think median (ms) | think p95 (ms) | first-choice | spin match | start resends |\n",
        );
        text.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|\n");
        for game in &self.games {
            let winner = match game.winner {
                Some(0) => self.bots[0].name.clone(),
                Some(1) => self.bots[1].name.clone(),
                Some(slot) => format!("slot {slot}"),
                // `draws` is forbidden by the protocol: an undecided game is
                // `unresolved`, a forfeit is `no contest`, a stuck top-out is
                // `stuck`. They are different outcomes and must not merge.
                None => match game.reason.as_str() {
                    "Forfeit" => "no contest".to_string(),
                    "Stuck" => "stuck".to_string(),
                    _ => "unresolved".to_string(),
                },
            };
            text.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {} | {:.1} / {:.1} | {:.1} / {:.1} | {:.2} / {:.2} | {:.2} / {:.2} | {} |\n",
                game.seed,
                game.sheet,
                winner,
                game.reason,
                game.forfeit_cause.as_deref().unwrap_or("-"),
                game.turns,
                if game.verified { "yes" } else { "NO" },
                game.think_median_ms[0],
                game.think_median_ms[1],
                game.think_p95_ms[0],
                game.think_p95_ms[1],
                game.first_choice_rate[0],
                game.first_choice_rate[1],
                game.spin_match_rate[0],
                game.spin_match_rate[1],
                game.start_resends,
            ));
        }
        text.push_str("\n## Per-bot audit\n\n");
        text.push_str(
            "| slot | bot | visible rows | placements | spin mismatch | attack mismatch (same spin) | attack/piece | received/game | mean/max height | think > 200ms |\n",
        );
        text.push_str("|---|---|---|---|---|---|---|---|---|---|\n");
        for bot in &self.bots {
            text.push_str(&format!(
                "| {} | {} | {} | {} | {} / {} | {} / {} | {:.3} | {:.1} | {:.1} / {:.1} | {} |\n",
                bot.slot,
                bot.name,
                bot.visible_rows,
                bot.placements,
                bot.spin_mismatches,
                bot.spin_checked,
                bot.attack_mismatches_same_spin,
                bot.attack_checked,
                bot.attack_per_piece,
                bot.received_per_game,
                bot.mean_height,
                bot.max_height,
                bot.think_over_budget,
            ));
        }
        text.push_str("\n## Notes\n\n");
        for note in &self.notes {
            text.push_str(&format!("- {note}\n"));
        }
        text
    }
}

/// Runs every (seed, sheet) pair, writes replays + audits and returns the summary.
/// Content check for the opponent decision log (protocol v1.32 §8.3.1.2).
///
/// A file that merely exists is not evidence: it can be 0 bytes, end in a
/// partial JSON line, or stop before the game did. For a TBP transcript we
/// require one `suggestion` per **opponent turn**, one `play` per opponent
/// turn (minus one when the opponent forfeited on its last turn), exactly one
/// initial `start` (garbage resends are allowed), and non-empty suggestions
/// unless the opponent forfeited. For an attax decision log we require one
/// decision line per opponent turn.
///
/// The opponent does not play the last turn when it wins (the game ends on the
/// loser's turn), so the caller passes the opponent's turn count, not the
/// replay's total turns.
/// Recompute the opener-phase lines (first 14 placements per slot) from a
/// replay. Used when a verified game is resumed: the audit may predate the
/// `opener_lines` field.
fn spin_placements_from_replay(path: &std::path::Path) -> [u32; 2] {
    let mut spins = [0u32; 2];
    if let Ok(records) = crate::replay::read_replay(path) {
        for record in &records {
            if let crate::replay::ReplayRecord::Turn(turn) = record {
                for placement in &turn.placements {
                    let slot = placement.slot as usize;
                    if slot < 2 && placement.spin != "none" {
                        spins[slot] += 1;
                    }
                }
            }
        }
    }
    spins
}

fn opener_lines_from_replay(path: &std::path::Path) -> [u32; 2] {
    let mut lines = [0u32; 2];
    let mut placements = [0u32; 2];
    if let Ok(records) = crate::replay::read_replay(path) {
        for record in &records {
            if let crate::replay::ReplayRecord::Turn(turn) = record {
                for placement in &turn.placements {
                    let slot = placement.slot as usize;
                    if slot < 2 && placements[slot] < 14 {
                        lines[slot] += u32::from(placement.lines);
                        placements[slot] += 1;
                    }
                }
            }
        }
    }
    lines
}

fn check_opponent_log(
    path: &std::path::Path,
    expected_suggestions: u32,
    expected_plays: u32,
    forfeit_by_opponent: bool,
    tbp: bool,
) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("read: {error}"))?;
    if text.trim().is_empty() {
        return Err("empty log".into());
    }
    let mut lines = 0u32;
    let mut starts = 0u32;
    let mut initial_starts = 0u32;
    let mut suggestions = 0u32;
    let mut nonempty_suggestions = 0u32;
    let mut plays = 0u32;
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(line)
            .map_err(|error| format!("line {} is not complete JSON: {error}", index + 1))?;
        lines += 1;
        if tbp {
            match value.get("type").and_then(|value| value.as_str()) {
                Some("start") => {
                    starts += 1;
                    // The initial start has no reason; garbage resends carry
                    // `reason: "garbage"` (protocol §5.4).
                    if value.get("reason").is_none() {
                        initial_starts += 1;
                    }
                }
                Some("suggestion") => {
                    suggestions += 1;
                    let has_candidate = value
                        .get("payload")
                        .and_then(|payload| payload.get("moves"))
                        .and_then(|moves| moves.as_array())
                        .map(|moves| !moves.is_empty())
                        .unwrap_or(false);
                    if has_candidate {
                        nonempty_suggestions += 1;
                    }
                }
                Some("play") => plays += 1,
                _ => {}
            }
        }
    }
    if tbp {
        if starts == 0 {
            return Err("no start message".into());
        }
        if initial_starts != 1 {
            return Err(format!("initial start count {initial_starts} != 1"));
        }
        if suggestions != expected_suggestions {
            return Err(format!(
                "suggestion count {suggestions} != expected {expected_suggestions}"
            ));
        }
        if !forfeit_by_opponent && nonempty_suggestions != suggestions {
            return Err(format!(
                "{} of {suggestions} suggestions are empty",
                suggestions - nonempty_suggestions
            ));
        }
        if nonempty_suggestions == 0 {
            return Err("no suggestion with a candidate".into());
        }
        if plays != expected_plays {
            return Err(format!("play count {plays} != expected {expected_plays}"));
        }
    } else if lines != expected_suggestions {
        return Err(format!(
            "decision count {lines} != expected {expected_suggestions}"
        ));
    }
    Ok(())
}

fn check_game_opponent_log(
    config: &MatchConfig,
    audit: &GameAudit,
    logs: &Path,
    name: &str,
    replay_path: &Path,
) -> Result<(), String> {
    if config.self_play || (config.tbp_opponent.is_none() && config.attax.is_none()) {
        return Ok(());
    }
    let tbp = config.tbp_opponent.is_some();
    let suffix = if tbp { "opponent" } else { "attax" };
    let plays = audit.totals[1].pieces_placed;
    let forfeit = audit.reason == "Forfeit" && audit.forfeit_slot == Some(1);
    let path = logs.join(format!("{name}-{suffix}.jsonl"));
    check_opponent_log(&path, plays + u32::from(forfeit), plays, forfeit, tbp)?;
    if !tbp {
        return Ok(());
    }
    let records = read_replay(replay_path).map_err(|error| error.to_string())?;
    let expected = records.iter().filter_map(|record| match record {
        ReplayRecord::Turn(turn) => turn.placements.iter().find(|placement| placement.slot == 1),
        _ => None,
    });
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    let mut expected = expected.peekable();
    let mut suggestion = None;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let event: serde_json::Value =
            serde_json::from_str(line).map_err(|error| error.to_string())?;
        match event["type"].as_str() {
            Some("suggestion") => {
                let payload: intetrigence_tbp::SuggestionPayload =
                    serde_json::from_value(event["payload"].clone())
                        .map_err(|error| error.to_string())?;
                suggestion = Some(payload);
            }
            Some("play") => {
                let report = expected.next().ok_or("unexpected transcript play")?;
                let kind =
                    crate::replay::parse_piece(&report.piece).ok_or("invalid replay piece")?;
                let rotation = intetrigence_core::Rotation::from_u8(report.rotation)
                    .ok_or("invalid replay rotation")?;
                let cells = crate::movegen::core_cells(kind, rotation, report.x, report.y);
                let chosen: intetrigence_tbp::Move = serde_json::from_value(event["move"].clone())
                    .map_err(|error| error.to_string())?;
                let candidate = suggestion.take().and_then(|payload| {
                    payload.moves.get(report.candidate_index as usize).cloned()
                });
                if chosen.location.kind.to_core() != kind
                    || intetrigence_tbp::location_cells(&chosen.location) != cells
                    || crate::replay::spin_name(chosen.spin.to_core()) != report.spin
                    || candidate.is_none_or(|candidate| {
                        candidate.location.kind.to_core() != kind
                            || intetrigence_tbp::location_cells(&candidate.location) != cells
                    })
                {
                    return Err("opponent transcript placement doesn't match the replay".into());
                }
            }
            _ => {}
        }
    }
    if expected.peek().is_some() {
        return Err("opponent transcript is missing replayed placements".into());
    }
    Ok(())
}

fn opponent_build_id(config: &MatchConfig) -> Option<String> {
    if config.self_play {
        return None;
    }
    let mut paths = Vec::new();
    if let Some(tbp) = &config.tbp_opponent {
        paths.push(PathBuf::from(&tbp.program));
        for arg in &tbp.args {
            paths.push(PathBuf::from(arg));
        }
        if let Some(cwd) = &tbp.cwd {
            paths.extend([
                cwd.join("config.json"),
                cwd.join("bin/tbp/tbp"),
                cwd.join("bin/tbp/tbp.exe"),
            ]);
        }
        if let Some((_, path)) = tbp.env.iter().find(|(key, _)| key == "CLYS_TBP_BIN") {
            paths.push(PathBuf::from(path));
        } else if let Some(path) = std::env::var_os("CLYS_TBP_BIN") {
            paths.push(PathBuf::from(path));
        }
    } else if let Some(attax) = &config.attax {
        paths.push(attax.entry_point());
        paths.push(attax.dir.join("src/ai/bot/movegen.ts"));
    }
    let mut hash = DefaultHasher::new();
    let mut found = false;
    for path in paths.into_iter().filter(|path| path.is_file()) {
        if let Ok(bytes) = std::fs::read(&path) {
            found = true;
            path.hash(&mut hash);
            bytes.hash(&mut hash);
        }
    }
    found.then(|| format!("{:016x}", hash.finish()))
}

pub fn run_match(config: &MatchConfig) -> Result<MatchSummary, String> {
    if config.seeds.is_empty()
        || config.seeds.iter().collect::<HashSet<_>>().len() != config.seeds.len()
        || config.sheets.is_empty()
        || config
            .sheets
            .iter()
            .map(|sheet| sheet.as_str())
            .collect::<HashSet<_>>()
            .len()
            != config.sheets.len()
        || config.turn_cap == 0
        || config.frames_per_turn == 0
    {
        return Err("match requires distinct seeds and sheets and positive time limits".into());
    }
    let build_commit = config.build_commit.clone().or_else(git_short_head);
    let (search_depth, search_width, search_threads) = match &config.bot {
        BotChoice::Search(search) | BotChoice::Human(search) => (
            search.depth as u32,
            search.width as u32,
            search.threads as u32,
        ),
        BotChoice::Baseline => (0, 0, 0),
    };
    // The resume check needs the identity the new games will carry: a replay
    // is only reusable when the same bot (not just the same checkout) played
    // it, and when the binary was built from the same sources.
    let expected_bot_name = match &config.bot {
        BotChoice::Search(_) => "intetrigence",
        BotChoice::Human(_) => "intetrigence-human",
        BotChoice::Baseline => "intetrigence-baseline",
    };
    let build_id = crate::BUILD_ID;
    let opponent_build_id = opponent_build_id(config);
    let replays = config.out_dir.join("replays");
    let audits_dir = config.out_dir.join("audit");
    let logs = config.out_dir.join("logs");
    for dir in [&replays, &audits_dir, &logs] {
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("create {}: {error}", dir.display()))?;
    }
    let mut identity = config.clone();
    identity.started_at.clear();
    identity.notes.clear();
    identity.out_dir = PathBuf::new();
    identity.resume = false;
    let mut hash = DefaultHasher::new();
    build_id.hash(&mut hash);
    opponent_build_id.hash(&mut hash);
    format!("{identity:?}").hash(&mut hash);
    let run_id = format!("{:016x}", hash.finish());
    let manifest = config.out_dir.join("match-id");
    if config.resume {
        match std::fs::read_to_string(&manifest) {
            Ok(previous) if previous == run_id => {}
            _ => return Err("cannot resume: missing or different match configuration".into()),
        }
    } else {
        if [&replays, &audits_dir, &logs].iter().any(|dir| {
            dir.read_dir()
                .is_ok_and(|mut entries| entries.next().is_some())
        }) {
            return Err(
                "match output already contains games; use a new directory or matching --resume"
                    .into(),
            );
        }
        std::fs::write(&manifest, &run_id)
            .map_err(|error| format!("write match identity: {error}"))?;
    }

    let mut audits = Vec::new();
    let mut resumed_games = 0u32;
    let mut measurement_incomplete = 0u32;
    for repeat in 0..config.repeat.max(1) {
        for &seed in &config.seeds {
            for &sheet in &config.sheets {
                let name = if repeat == 0 {
                    format!("seed-{seed}-sheet-{}", sheet.as_str())
                } else {
                    format!("seed-{seed}-sheet-{}-r{repeat}", sheet.as_str())
                };
                let replay_path = replays.join(format!("{name}.jsonl"));
                let audit_path = audits_dir.join(format!("{name}.json"));
                let log_path = logs.join(format!("{name}-attax.jsonl"));
                let stderr_path = logs.join(format!("{name}-attax-stderr.log"));

                if config.resume && replay_path.exists() && audit_path.exists() {
                    let previous = std::fs::read_to_string(&audit_path)
                        .ok()
                        .and_then(|text| serde_json::from_str::<GameAudit>(&text).ok());
                    if let Some(mut audit) = previous {
                        let same_build = audit.bots[0].build_id.as_deref() == Some(build_id)
                            || (audit.bots[0].build_id.is_none()
                                && audit.bots[0].commit == build_commit);
                        if audit.bots[0].name == expected_bot_name
                            && same_build
                            && audit.seed == seed
                            && audit.sheet == sheet.as_str()
                            && audit.repeat == repeat
                            && check_game_opponent_log(config, &audit, &logs, &name, &replay_path)
                                .is_ok()
                        {
                            if let Ok(verify) = verify_audit(&replay_path, &audit) {
                                audit.verify = verify;
                                audit.opener_lines = opener_lines_from_replay(&replay_path);
                                audit.spin_placements = spin_placements_from_replay(&replay_path);
                                println!("{name}: resumed (verified)");
                                audits.push(audit);
                                resumed_games += 1;
                                continue;
                            }
                        }
                    }
                    println!("{name}: rerunning incomplete or inconsistent evidence");
                }

                // A fresh game must not append to a previous run's logs: the TBP
                // transcript and the attax decision log are opened in append mode.
                // Resumed games are handled above and keep their logs.
                let transcript_path = logs.join(format!("{name}-opponent.jsonl"));
                for path in [&log_path, &stderr_path, &transcript_path] {
                    let _ = std::fs::remove_file(path);
                }

                let mut bot: Box<dyn Agent> = match &config.bot {
                    BotChoice::Baseline => Box::new(BaselineBot::new()),
                    BotChoice::Search(search) => {
                        let mut bot_config =
                            crate::bot_agent::BotAgentConfig::new(search.as_ref().clone());
                        bot_config.commit = build_commit.clone();
                        bot_config.args.extend(config.weights_note.clone());
                        Box::new(crate::bot_agent::BotAgent::new(bot_config))
                    }
                    BotChoice::Human(search) => {
                        let mut bot_config =
                            crate::bot_agent::BotAgentConfig::human(search.as_ref().clone());
                        bot_config.commit = build_commit.clone();
                        bot_config.args.extend(config.weights_note.clone());
                        Box::new(crate::bot_agent::BotAgent::new(bot_config))
                    }
                };
                let mut opponent: Box<dyn Agent> = if config.self_play {
                    let mut bot_config = match &config.bot {
                        BotChoice::Search(search) => {
                            crate::bot_agent::BotAgentConfig::new(search.as_ref().clone())
                        }
                        BotChoice::Human(search) => {
                            crate::bot_agent::BotAgentConfig::human_alt(search.as_ref().clone())
                        }
                        BotChoice::Baseline => {
                            return Err("--self-play requires --bot search or --bot human".into());
                        }
                    };
                    bot_config.commit = git_short_head();
                    bot_config.args.extend(config.weights_note.clone());
                    Box::new(crate::bot_agent::BotAgent::new(bot_config))
                } else if let Some(tbp) = &config.tbp_opponent {
                    let mut host = tbp.host_config();
                    host.stderr_path = Some(stderr_path.clone());
                    let mut tbp_config = TbpAgentConfig::new(host);
                    tbp_config.commit = tbp.commit.clone();
                    tbp_config.build_id = opponent_build_id.clone();
                    tbp_config.name = Some(tbp.name.clone());
                    tbp_config.visible_rows = tbp.visible_rows;
                    tbp_config.supports_180 = tbp.supports_180;
                    tbp_config.request_window_ms = tbp.request_window_ms;
                    tbp_config.suggest_delay_ms = tbp.suggest_delay_ms;
                    tbp_config.retry_empty_suggest_ms = tbp.retry_empty_suggest_ms;
                    tbp_config.transcript = Some(logs.join(format!("{name}-opponent.jsonl")));
                    Box::new(TbpAgent::new(tbp_config))
                } else {
                    match &config.attax {
                        Some(attax) => {
                            let mut host = HostConfig::new(
                                attax.bun.clone(),
                                vec![attax.entry_point().to_string_lossy().to_string()],
                            );
                            host.timeout = attax.timeout;
                            host.stderr_path = Some(stderr_path.clone());
                            host.env = attax.env.clone();
                            let mut tbp_config = TbpAgentConfig::new(host);
                            tbp_config.commit = attax.commit.clone();
                            tbp_config.build_id = opponent_build_id.clone();
                            tbp_config.bun_version = attax.bun_version.clone();
                            tbp_config.visible_rows = if attax.visible_rows == 0 {
                                detect_attax_visible_rows(&attax.dir)
                            } else {
                                attax.visible_rows
                            };
                            tbp_config.supports_180 = attax.supports_180;
                            tbp_config.decision_log = Some(log_path.clone());
                            tbp_config.transcript =
                                Some(logs.join(format!("{name}-opponent.jsonl")));
                            Box::new(TbpAgent::new(tbp_config))
                        }
                        // No external bot: run the harness against itself offline.
                        None => Box::new(BaselineBot::with_name("baseline-opponent")),
                    }
                };

                let round_config = RoundConfig {
                    seed,
                    sheet,
                    turn_cap: config.turn_cap,
                    frames_per_turn: config.frames_per_turn,
                    rules: config.rules.clone(),
                    protocol: config.protocol.clone(),
                    started_at: config.started_at.clone(),
                    profile: config.profile,
                    deterministic: config.deterministic,
                    threads: search_threads,
                };

                let mut agents: [&mut dyn Agent; 2] = [bot.as_mut(), opponent.as_mut()];
                let report = run_round(&round_config, &mut agents)
                    .map_err(|error| format!("{name}: {error}"))?;

                write_replay(&replay_path, &report.records)
                    .map_err(|error| format!("write {}: {error}", replay_path.display()))?;
                let verify = verify_replay(&replay_path)
                    .map_err(|error| format!("verify {}: {error}", replay_path.display()))?;

                let mut audit = report.audit;
                if config.self_play || config.attax.is_none() {
                    audit.attax = None;
                }
                audit.replay = format!("replays/{name}.jsonl");
                audit.verify = verify;
                audit.queue_invariant_violations =
                    report.agent_audits[1].queue_invariant_violations;
                audit
                    .write(&audit_path)
                    .map_err(|error| format!("write {}: {error}", audit_path.display()))?;

                let log_check = check_game_opponent_log(config, &audit, &logs, &name, &replay_path);
                if !replay_path.exists() || !audit_path.exists() || log_check.is_err() {
                    measurement_incomplete += 1;
                    eprintln!(
                        "{name}: measurement incomplete (replay={} audit={} opponent_log={})",
                        replay_path.exists(),
                        audit_path.exists(),
                        log_check.as_ref().err().map(String::as_str).unwrap_or("ok")
                    );
                }
                println!(
                    "{name}: winner={:?} reason={} turns={} verified={} mismatches={}",
                    audit.winner,
                    audit.reason,
                    audit.turns,
                    audit.verify.ok,
                    audit.verify.mismatches.len()
                );
                audits.push(audit);
            }
        }
    }

    let mut notes = config.notes.clone();
    match &config.bot {
        BotChoice::Search(search) if config.deterministic => notes.push(format!(
            "The intetrigence search is deterministic: depth {} width {} over {} thread(s), no wall-clock deadline. Our moves are a pure function of the position sequence; the opponent is a separate process, so the same seed does not reproduce the same game. The replay is the record.",
            search.depth, search.width, search.threads
        )),
        BotChoice::Search(search) => notes.push(format!(
            "The intetrigence search is non-deterministic (anytime, {} thread(s), {} ms): the same seed can produce different games; the replay is the record.",
            search.threads,
            search.budget.as_millis()
        )),
        BotChoice::Human(search) => notes.push(format!(
            "The intetrigence side runs in human-reference mode (Honey Cup / Stray Cannon openers, PC solver, 7-piece DPC, midgame templates & donations; midgame search depth {} width {} over {} thread(s)).",
            search.depth, search.width, search.threads
        )),
        BotChoice::Baseline => notes.push(
            "The intetrigence side is the in-process baseline, not the search bot.".into(),
        ),
    }
    let mut summary = summarize(&audits, notes);
    summary.resumed_games = resumed_games;
    summary.deterministic = config.deterministic;
    summary.depth = search_depth;
    summary.width = search_width;
    summary.threads = search_threads;
    if config.deterministic && summary.bots[0].think_over_100ms > 0 {
        summary.load_note = Some(format!(
            "possible contamination: {} move(s) over 100 ms in deterministic mode (expected 0)",
            summary.bots[0].think_over_100ms
        ));
    }
    summary.measurement_complete = measurement_incomplete == 0;
    summary.attax_patch_sha256 = config
        .attax
        .as_ref()
        .and_then(|attax| attax.patch_sha256.clone());
    if resumed_games > 0 {
        println!("resume: {resumed_games} verified game(s) reused");
    }
    summary
        .write(&config.out_dir)
        .map_err(|error| format!("write summary: {error}"))?;
    Ok(summary)
}

/// Loads every audit JSON in `<dir>/audit`.
pub fn load_audits(dir: &Path) -> Result<Vec<GameAudit>, String> {
    let audit_dir = dir.join("audit");
    let mut audits = Vec::new();
    let entries = std::fs::read_dir(&audit_dir)
        .map_err(|error| format!("read {}: {error}", audit_dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        let mut audit: GameAudit = serde_json::from_str(&text)
            .map_err(|error| format!("parse {}: {error}", path.display()))?;
        let replay_path = dir
            .join("replays")
            .join(path.file_name().unwrap())
            .with_extension("jsonl");
        audit.verify = verify_audit(&replay_path, &audit)?;
        audits.push(audit);
    }
    audits.sort_by_key(|audit| (audit.seed, audit.sheet.clone()));
    Ok(audits)
}

fn verify_audit(path: &Path, audit: &GameAudit) -> Result<VerifyReport, String> {
    let records = read_replay(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let (Some(ReplayRecord::Header(header)), Some(ReplayRecord::Result(result))) =
        (records.first(), records.last())
    else {
        return Err(format!("missing header or result in {}", path.display()));
    };
    if header.seed != audit.seed
        || header.sheet != audit.sheet
        || header.profile != audit.profile
        || result.winner != audit.winner
        || result.reason != audit.reason
        || result.turns != audit.turns
        || result.forfeit_slot != audit.forfeit_slot
        || result.per_player.iter().any(|player| {
            audit
                .totals
                .get(usize::from(player.slot))
                .is_none_or(|total| {
                    total.pieces_placed != player.pieces_placed
                        || total.lines_cleared != player.lines_cleared
                        || total.sent_total != player.sent_total
                        || total.received_total != player.received_total
                        || total.attack_total != player.attack_total
                })
        })
    {
        return Err(format!("audit and replay disagree for {}", path.display()));
    }
    let verify =
        verify_replay(path).map_err(|error| format!("verify {}: {error}", path.display()))?;
    if !verify.ok {
        return Err(format!("replay failed verification: {}", path.display()));
    }
    Ok(verify)
}

/// Re-verifies every replay under `<dir>/replays`.
pub fn verify_all(dir: &Path) -> Result<Vec<(String, VerifyReport)>, String> {
    let replay_dir = dir.join("replays");
    let mut reports = Vec::new();
    let entries = std::fs::read_dir(&replay_dir)
        .map_err(|error| format!("read {}: {error}", replay_dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let report =
            verify_replay(&path).map_err(|error| format!("verify {}: {error}", path.display()))?;
        reports.push((path.display().to_string(), report));
    }
    reports.sort_by(|a, b| a.0.cmp(&b.0));
    if reports.is_empty() {
        return Err(format!("no replays under {}", replay_dir.display()));
    }
    Ok(reports)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::BotDescriptor;
    use crate::replay::BotRecord;

    #[test]
    fn tbp_opponent_defaults_are_conservative() {
        // None of CC2, clys or attax has 180-degree rotation. The default must
        // be the conservative side: a 180-only placement the opponent cannot
        // make would otherwise be accepted and change the forfeit class.
        let config = TbpOpponentConfig::new("cc2", "cold-clear-2.exe", Vec::new());
        assert!(!config.supports_180);
        assert_eq!(config.visible_rows, 40);
        // A generic TBP bot gets no empty-suggest retry; the CLI sets the
        // probe for opponents that need it.
        assert_eq!(config.retry_empty_suggest_ms, 0);
    }

    #[test]
    fn bot_record_keeps_the_build_and_conditions() {
        let record = BotRecord::from(&BotDescriptor {
            name: "Cold Clear 2".into(),
            version: Some("0.1.0".into()),
            commit: Some("ed8b193".into()),
            args: vec!["cold-clear-2.exe".into()],
            visible_rows: 40,
            supports_180: false,
            build_id: Some("0123456789abcdef".into()),
            threads: None,
            suggest_delay_ms: Some(100),
            retry_empty_suggest_ms: Some(2000),
        });
        let json = serde_json::to_string(&record).unwrap();
        let back: BotRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(back.build_id.as_deref(), Some("0123456789abcdef"));
        assert_eq!(back.suggest_delay_ms, Some(100));
        assert_eq!(back.retry_empty_suggest_ms, Some(2000));
        assert!(!back.supports_180);
    }
    #[test]
    fn opponent_log_content_check_rejects_truncated_transcripts() {
        let dir = std::env::temp_dir().join(format!("arena-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("transcript.jsonl");
        let mut text = String::from(
            "{\"type\":\"start\",\"payload\":{}}
",
        );
        for _ in 0..3 {
            text.push_str(
                "{\"type\":\"suggestion\",\"payload\":{\"moves\":[{\"location\":{}}]}}
",
            );
            text.push_str(
                "{\"type\":\"play\",\"move\":{}}
",
            );
        }
        std::fs::write(&path, &text).unwrap();
        assert!(check_opponent_log(&path, 3, 3, false, true).is_ok());

        // A log that stops after 2 of 3 turns exists but is not complete.
        let truncated = text.lines().take(5).collect::<Vec<_>>().join(
            "
",
        );
        std::fs::write(&path, truncated).unwrap();
        assert!(check_opponent_log(&path, 3, 3, false, true).is_err());

        // A 0-byte file exists but carries no evidence.
        std::fs::write(&path, "").unwrap();
        assert!(check_opponent_log(&path, 3, 3, false, true).is_err());

        // The log has one more suggestion than expected: the old
        // "winner does not play the last turn" rule produced exactly this
        // mismatch (s2-spec-lead's failure 8).
        std::fs::write(&path, &text).unwrap();
        assert!(check_opponent_log(&path, 2, 3, false, true).is_err());

        // A partial final line is not valid JSON.
        std::fs::write(
            &path,
            "{\"type\":\"start\"}
{\"type\":\"suggestion\"",
        )
        .unwrap();
        assert!(check_opponent_log(&path, 1, 1, false, true).is_err());

        // A forfeit has one fewer play than suggestions.
        let mut forfeit = String::from(
            "{\"type\":\"start\",\"payload\":{}}
",
        );
        forfeit.push_str(
            "{\"type\":\"suggestion\",\"payload\":{\"moves\":[{}]}}
",
        );
        forfeit.push_str(
            "{\"type\":\"suggestion\",\"payload\":{\"moves\":[]}}
",
        );
        forfeit.push_str(
            "{\"type\":\"play\",\"move\":{}}
",
        );
        std::fs::write(&path, forfeit).unwrap();
        assert!(check_opponent_log(&path, 2, 1, true, true).is_ok());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn wilson_interval_is_sane() {
        let (low, high) = wilson_interval(10, 10, 1.959_964);
        assert!(low < 1.0 && high > 0.99);
        let (low, high) = wilson_interval(0, 10, 1.959_964);
        assert_eq!(low, 0.0);
        assert!(high > 0.0);
    }

    #[test]
    fn summary_markdown_contains_the_gate_evidence() {
        let summary = MatchSummary {
            schema: "x".into(),
            started_at: "unix:0".into(),
            profile: "official".into(),
            games: vec![],
            wins: 0,
            losses: 0,
            unresolved: 0,
            no_contest: 0,
            stuck: 0,
            forfeits: 0,
            depth: 0,
            width: 0,
            threads: 0,
            deterministic: false,
            load_note: None,
            build_id: "test".into(),
            binary: "test".into(),
            wins_topout: 0,
            wins_turncap: 0,
            losses_turncap: 0,
            wins_forfeit_vision: 0,
            wins_forfeit_other: 0,
            forfeit_vision: 0,
            forfeit_other: 0,
            forfeit_unknown: 0,
            losses_topout: 0,
            losses_forfeit: 0,
            turncap: 0,
            kick_union_only: 0,
            surge_released: [0, 0],
            max_b2b_streak: [0, 0],
            turns_with_b2b_ge_4: [0, 0],
            win_rate: 0.0,
            wilson_low: 0.0,
            wilson_high: 1.0,
            verified: 0,
            verify_failures: 0,
            resumed_games: 0,
            measurement_complete: true,
            attax_patch_sha256: None,
            attax: None,
            bots: [
                BotAggregate {
                    slot: 0,
                    name: "a".into(),
                    placements: 0,
                    spin_checked: 0,
                    spin_mismatches: 0,
                    attack_checked: 0,
                    attack_mismatches: 0,
                    attack_mismatches_same_spin: 0,
                    think_over_budget: 0,
                    attack_per_piece: 0.0,
                    received_per_game: 0.0,
                    visible_rows: 0,
                    mean_height: 0.0,
                    max_height: 0.0,
                    ..Default::default()
                },
                BotAggregate {
                    slot: 1,
                    name: "b".into(),
                    placements: 0,
                    spin_checked: 0,
                    spin_mismatches: 0,
                    attack_checked: 0,
                    attack_mismatches: 0,
                    attack_mismatches_same_spin: 0,
                    think_over_budget: 0,
                    attack_per_piece: 0.0,
                    received_per_game: 0.0,
                    visible_rows: 0,
                    mean_height: 0.0,
                    max_height: 0.0,
                    ..Default::default()
                },
            ],
            notes: vec!["note".into()],
        };
        let markdown = summary.to_markdown();
        assert!(markdown.contains("replay verified: 0/0"));
        assert!(markdown.contains("note"));
    }
}
