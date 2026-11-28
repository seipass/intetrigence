//! Replay -> MP4 renderer.
//!
//! The renderer re-simulates a replay with the same [`Engine`] the referee uses,
//! checks every recorded board hash while doing so, and only then draws frames.
//! The video is therefore a rendering of the verified state, not a guess from
//! the recorded placements.
//!
//! Frames are raw RGB24 written to an `ffmpeg` pipe (`libx264`, yuv420p), so no
//! image or video crate is needed. Layout: two 10x20 boards, hold, five preview
//! pieces, pending garbage, combo/B2B/attack/lines/think counters, and an end
//! card with the winner and the reason.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use intetrigence_bot::{MidgamePattern, analyse, analyse_midgame};
use intetrigence_core::{Board, Cell, PieceKind, Rotation, SpinType};

use crate::engine::{Engine, PlacementTarget, board_hash};
use crate::font;
use crate::replay::{self, ForfeitCause, Header, ReplayRecord, ResultRecord};

/// Rendering parameters.
#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    /// Optional override for rendered frames per turn (`None` = use replay header).
    pub frames_per_turn: Option<u64>,
    /// Seconds of end card after the last turn.
    pub end_card_seconds: f32,
    /// Stop after this many turns (for quick previews).
    pub max_turns: Option<u32>,
    /// Print progress every this many frames (0 disables).
    pub progress_every: u64,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            fps: 60,
            width: 1280,
            height: 720,
            frames_per_turn: None,
            end_card_seconds: 3.0,
            max_turns: None,
            progress_every: 600,
        }
    }
}

/// Optional series context displayed in the header, title card, and end card.
#[derive(Clone, Debug)]
pub struct SeriesContext {
    pub game_index: usize,
    pub total_games: usize,
    /// Running wins `[slot0, slot1]` BEFORE this game finishes.
    pub score_before: [u32; 2],
    /// Running wins `[slot0, slot1]` AFTER this game finishes.
    pub score_after: [u32; 2],
}

/// Parameters for rendering a multi-game match directory into one single MP4.
#[derive(Clone, Debug)]
pub struct SeriesRenderOptions {
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    /// Rendered frames per turn (`None` = replay header's `frames_per_turn`).
    pub frames_per_turn: Option<u64>,
    /// Seconds of title card before each game.
    pub title_seconds: f32,
    /// Seconds of end card after each game.
    pub end_card_seconds: f32,
    /// Seconds of final series summary card after the last game.
    pub outro_seconds: f32,
    /// Stop after this many games (`None` = all games).
    pub max_games: Option<usize>,
    /// Zero-based index of the first game to render.
    pub start_game: usize,
    /// Reuse existing non-empty per-game segments.
    pub resume: bool,
    /// Keep per-game segment MP4s after concatenation.
    pub keep_segments: bool,
    /// Where to store temporary segments (defaults to `<out_dir>/segments`).
    pub segment_dir: Option<PathBuf>,
}

impl Default for SeriesRenderOptions {
    fn default() -> Self {
        Self {
            fps: 30,
            width: 1280,
            height: 720,
            frames_per_turn: Some(12),
            title_seconds: 1.5,
            end_card_seconds: 2.5,
            outro_seconds: 4.0,
            max_games: None,
            start_game: 0,
            resume: false,
            keep_segments: false,
            segment_dir: None,
        }
    }
}

/// Summary of a concatenated multi-game series render.
#[derive(Clone, Debug)]
pub struct SeriesRenderReport {
    pub games: usize,
    pub verified_games: usize,
    pub frames: u64,
    pub duration_seconds: f64,
    pub score: [u32; 2],
    pub draws: u32,
    pub total_turns: u32,
    pub total_tsd: [u32; 2],
    pub total_tst: [u32; 2],
    pub total_quad: [u32; 2],
    pub total_pc: [u32; 2],
    pub output: PathBuf,
    pub segments: Vec<PathBuf>,
}

/// What was rendered.
#[derive(Clone, Debug)]
pub struct RenderReport {
    pub seed: u64,
    pub sheet: String,
    pub turns: u32,
    pub frames: u64,
    pub duration_seconds: f64,
    pub output: PathBuf,
    pub winner: Option<u8>,
    pub reason: String,
    pub forfeit_cause: Option<String>,
    pub verified: bool,
}

/// Renders `replay_path` to `out_path`.
///
/// Fails when the replay does not verify: a video that disagrees with the
/// replay is worse than no video.
pub fn render_replay(
    replay_path: &Path,
    out_path: &Path,
    options: &RenderOptions,
) -> Result<RenderReport, String> {
    let verify = replay::verify_replay(replay_path).map_err(|error| format!("verify: {error}"))?;
    if !verify.ok {
        return Err(format!(
            "replay verification failed ({} mismatches): {:?}",
            verify.mismatches.len(),
            &verify.mismatches[..verify.mismatches.len().min(5)]
        ));
    }
    let records = replay::read_replay(replay_path).map_err(|error| format!("read: {error}"))?;
    let header = match records.first() {
        Some(ReplayRecord::Header(header)) => header.clone(),
        _ => return Err("first record is not the header".into()),
    };
    let simulation = simulate(&records, &header, options.max_turns)?;

    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("create dir: {error}"))?;
    }
    let mut child = spawn_ffmpeg(out_path, options.fps, options.width, options.height)?;
    let mut stdin = std::io::BufWriter::new(
        child
            .stdin
            .take()
            .ok_or_else(|| "ffmpeg stdin unavailable".to_string())?,
    );

    let mut canvas = Canvas::new(1280, 720);
    let frames_per_turn = options
        .frames_per_turn
        .unwrap_or(header.frames_per_turn)
        .max(1);
    let mut frames = 0u64;
    let draw = DrawContext {
        header: &header,
        options,
        result: simulation.result.as_ref(),
        series: None,
    };
    for (index, snapshot) in simulation.turns.iter().enumerate() {
        let next = simulation.turns.get(index + 1);
        for frame in 0..frames_per_turn {
            canvas.clear(BACKGROUND);
            draw.draw_turn(&mut canvas, snapshot, next, frame, frames_per_turn);
            stdin
                .write_all(&canvas.data)
                .map_err(|error| format!("ffmpeg pipe: {error}"))?;
            frames += 1;
            if options.progress_every > 0 && frames % options.progress_every == 0 {
                eprintln!(
                    "render: {} frames ({:.1}s)",
                    frames,
                    frames as f64 / options.fps as f64
                );
            }
        }
    }
    // End card.
    let end_frames = (options.end_card_seconds * options.fps as f32).round() as u64;
    for frame in 0..end_frames {
        canvas.clear(BACKGROUND);
        draw.draw_end_card(&mut canvas, frame, end_frames);
        stdin
            .write_all(&canvas.data)
            .map_err(|error| format!("ffmpeg pipe: {error}"))?;
        frames += 1;
    }
    drop(stdin);
    let status = child
        .wait()
        .map_err(|error| format!("wait ffmpeg: {error}"))?;
    if !status.success() {
        return Err(format!("ffmpeg exited with {status}"));
    }
    let turns = simulation
        .turns
        .last()
        .map(|turn| turn.turn + 1)
        .unwrap_or(0);
    let duration_seconds = frames as f64 / options.fps as f64;
    Ok(RenderReport {
        seed: header.seed,
        sheet: header.sheet.clone(),
        turns,
        frames,
        duration_seconds,
        output: out_path.to_path_buf(),
        winner: simulation.result.as_ref().and_then(|result| result.winner),
        reason: simulation
            .result
            .as_ref()
            .map(|result| result.reason.clone())
            .unwrap_or_default(),
        forfeit_cause: simulation
            .result
            .as_ref()
            .and_then(|result| result.forfeit_cause)
            .map(|cause| cause.as_str().to_string()),
        verified: true,
    })
}

/// Renders all verified replays in `match_dir` (or `replays/` inside it) into
/// one single concatenated MP4 at `out_path`.
pub fn render_replay_series(
    match_dir: &Path,
    out_path: &Path,
    options: &SeriesRenderOptions,
) -> Result<SeriesRenderReport, String> {
    let replay_paths = discover_series_replays(match_dir)?;
    let total = replay_paths.len();
    if total == 0 {
        return Err(format!("no replay .jsonl files found in {}", match_dir.display()));
    }
    let start = options.start_game.min(total);
    let end = options
        .max_games
        .map(|count| (start + count).min(total))
        .unwrap_or(total);
    if start >= end {
        return Err(format!("no games selected (start {start}, total {total})"));
    }

    let segment_dir = options.segment_dir.clone().unwrap_or_else(|| {
        out_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("segments")
    });
    std::fs::create_dir_all(&segment_dir)
        .map_err(|error| format!("create {}: {error}", segment_dir.display()))?;

    let mut score = [0u32; 2];
    let mut draws = 0u32;
    let mut total_turns = 0u32;
    let mut total_tsd = [0u32; 2];
    let mut total_tst = [0u32; 2];
    let mut total_quad = [0u32; 2];
    let mut total_pc = [0u32; 2];
    let mut topouts = 0u32;
    let mut rendered_frames = 0u64;
    let mut segments = Vec::new();
    let mut first_header: Option<Header> = None;

    // Tally running score before `start` so headers stay accurate when slicing.
    for path in &replay_paths[..start] {
        let records = replay::read_replay(path).map_err(|error| format!("read {}: {error}", path.display()))?;
        if let Some(result) = records.iter().find_map(|r| match r {
            ReplayRecord::Result(res) => Some(res),
            _ => None,
        }) {
            match result.winner {
                Some(0) => score[0] += 1,
                Some(1) => score[1] += 1,
                _ => draws += 1,
            }
        }
    }

    let selected_count = end - start;
    for (offset, replay_path) in replay_paths[start..end].iter().enumerate() {
        let game_index = start + offset;
        let verify = replay::verify_replay(replay_path)
            .map_err(|error| format!("verify {}: {error}", replay_path.display()))?;
        if !verify.ok {
            return Err(format!(
                "replay {} failed verification ({} mismatches): {:?}",
                replay_path.display(),
                verify.mismatches.len(),
                &verify.mismatches[..verify.mismatches.len().min(5)]
            ));
        }
        let records = replay::read_replay(replay_path)
            .map_err(|error| format!("read {}: {error}", replay_path.display()))?;
        let header = match records.first() {
            Some(ReplayRecord::Header(header)) => header.clone(),
            _ => return Err(format!("{}: first record is not header", replay_path.display())),
        };
        if first_header.is_none() {
            first_header = Some(header.clone());
        }
        let simulation = simulate(&records, &header, None)?;
        let score_before = score;
        if let Some(result) = simulation.result.as_ref() {
            match result.winner {
                Some(0) => score[0] += 1,
                Some(1) => score[1] += 1,
                _ => draws += 1,
            }
            if result.reason == "TopOut" {
                topouts += 1;
            }
            total_turns += result.turns;
        }
        if let Some(last) = simulation.turns.last() {
            for slot in 0..2 {
                total_tsd[slot] += last.after[slot].tsd_count;
                total_tst[slot] += last.after[slot].tst_count;
                total_quad[slot] += last.after[slot].quad_count;
                total_pc[slot] += last.after[slot].pc_count;
            }
        }
        let series_ctx = SeriesContext {
            game_index,
            total_games: total,
            score_before,
            score_after: score,
        };

        let segment = segment_dir.join(format!("game-{:03}-seed-{}.mp4", game_index + 1, header.seed));
        if options.resume
            && segment
                .metadata()
                .map(|m| m.len() > 0)
                .unwrap_or(false)
        {
            eprintln!(
                "render-series: skip game {:02}/{:02} seed {} (existing segment)",
                game_index + 1,
                total,
                header.seed
            );
        } else {
            eprintln!(
                "render-series: game {:02}/{:02} seed {} sheet {} ({} turns, score {}-{})",
                game_index + 1,
                total,
                header.seed,
                header.sheet,
                simulation.turns.len(),
                score[0],
                score[1],
            );
            let frames = render_series_segment(
                &header,
                &simulation,
                &series_ctx,
                &segment,
                options,
            )?;
            rendered_frames += frames;
        }
        segments.push(segment);
    }

    // Optional series complete outro card after the final game.
    if options.outro_seconds > 0.0 {
        if let Some(ref header) = first_header {
            let outro_segment = segment_dir.join("game-999-outro.mp4");
            let outro_frames = render_series_outro(
                header,
                selected_count,
                score,
                draws,
                topouts,
                total_turns,
                total_tsd,
                total_tst,
                total_quad,
                total_pc,
                &outro_segment,
                options,
            )?;
            rendered_frames += outro_frames;
            segments.push(outro_segment);
        }
    }

    let list_path = segment_dir.join("concat.txt");
    let mut list = String::new();
    for segment in &segments {
        let path = segment
            .canonicalize()
            .unwrap_or_else(|_| segment.to_path_buf());
        let escaped = path
            .display()
            .to_string()
            .replace('\\', "/")
            .replace('\'', "'\\''");
        list.push_str(&format!("file '{escaped}'\n"));
    }
    std::fs::write(&list_path, list)
        .map_err(|error| format!("write {}: {error}", list_path.display()))?;
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    concat_series_segments(&list_path, out_path)?;

    let duration_seconds =
        probe_video_duration(out_path).unwrap_or_else(|| rendered_frames as f64 / options.fps as f64);
    if !options.keep_segments {
        for segment in &segments {
            let _ = std::fs::remove_file(segment);
        }
        let _ = std::fs::remove_file(&list_path);
        let _ = std::fs::remove_dir(&segment_dir);
    }
    Ok(SeriesRenderReport {
        games: selected_count,
        verified_games: selected_count,
        frames: rendered_frames,
        duration_seconds,
        score,
        draws,
        total_turns,
        total_tsd,
        total_tst,
        total_quad,
        total_pc,
        output: out_path.to_path_buf(),
        segments: if options.keep_segments {
            segments
        } else {
            Vec::new()
        },
    })
}

fn discover_series_replays(match_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let summary_path = match_dir.join("summary.json");
    if summary_path.is_file() {
        if let Ok(text) = std::fs::read_to_string(&summary_path) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(games) = value.get("games").and_then(|v| v.as_array()) {
                    let mut paths = Vec::with_capacity(games.len());
                    for game in games {
                        if let Some(rel) = game.get("replay").and_then(|v| v.as_str()) {
                            let path = match_dir.join(rel);
                            if path.is_file() {
                                paths.push(path);
                            }
                        }
                    }
                    if !paths.is_empty() {
                        return Ok(paths);
                    }
                }
            }
        }
    }
    let replay_dir = if match_dir.join("replays").is_dir() {
        match_dir.join("replays")
    } else {
        match_dir.to_path_buf()
    };
    let mut paths = Vec::new();
    let entries = std::fs::read_dir(&replay_dir)
        .map_err(|error| format!("read {}: {error}", replay_dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

fn spawn_ffmpeg(
    out_path: &Path,
    fps: u32,
    width: u32,
    height: u32,
) -> Result<std::process::Child, String> {
    let mut command = Command::new("ffmpeg");
    command.args([
        "-y",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        "1280x720",
        "-r",
        &fps.to_string(),
        "-i",
        "-",
        "-an",
        "-c:v",
        "libx264",
        "-preset",
        "fast",
        "-crf",
        "20",
        "-pix_fmt",
        "yuv420p",
    ]);
    if width != 1280 || height != 720 {
        command.args(["-vf", &format!("scale={width}:{height}")]);
    }
    command
        .args(["-movflags", "+faststart"])
        .arg(out_path)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|error| format!("spawn ffmpeg: {error}"))
}

fn render_series_segment(
    header: &Header,
    simulation: &Simulation,
    series: &SeriesContext,
    out_path: &Path,
    options: &SeriesRenderOptions,
) -> Result<u64, String> {
    let temporary = out_path.with_extension("tmp.mp4");
    let mut child = spawn_ffmpeg(&temporary, options.fps, options.width, options.height)?;
    let mut stdin = std::io::BufWriter::new(
        child
            .stdin
            .take()
            .ok_or_else(|| "ffmpeg stdin unavailable".to_string())?,
    );
    let draw_options = RenderOptions {
        fps: options.fps,
        width: 1280,
        height: 720,
        frames_per_turn: options.frames_per_turn,
        end_card_seconds: options.end_card_seconds,
        max_turns: None,
        progress_every: 0,
    };
    let draw = DrawContext {
        header,
        options: &draw_options,
        result: simulation.result.as_ref(),
        series: Some(series),
    };
    let mut canvas = Canvas::new(1280, 720);
    let mut frames = 0u64;

    let title_frames = (options.title_seconds * options.fps as f32).round() as u64;
    if title_frames > 0 {
        draw.draw_title_card(&mut canvas);
        for _ in 0..title_frames {
            stdin
                .write_all(&canvas.data)
                .map_err(|error| format!("ffmpeg pipe: {error}"))?;
            frames += 1;
        }
    }

    let frames_per_turn = options
        .frames_per_turn
        .unwrap_or(header.frames_per_turn)
        .max(1);
    for (index, snapshot) in simulation.turns.iter().enumerate() {
        let next = simulation.turns.get(index + 1);
        for frame in 0..frames_per_turn {
            draw.draw_turn(&mut canvas, snapshot, next, frame, frames_per_turn);
            stdin
                .write_all(&canvas.data)
                .map_err(|error| format!("ffmpeg pipe: {error}"))?;
            frames += 1;
        }
    }

    let end_frames = (options.end_card_seconds * options.fps as f32).round() as u64;
    for frame in 0..end_frames {
        draw.draw_end_card(&mut canvas, frame, end_frames);
        stdin
            .write_all(&canvas.data)
            .map_err(|error| format!("ffmpeg pipe: {error}"))?;
        frames += 1;
    }

    drop(stdin);
    let status = child
        .wait()
        .map_err(|error| format!("wait ffmpeg: {error}"))?;
    if !status.success() {
        return Err(format!("ffmpeg exited with {status} for {}", out_path.display()));
    }
    std::fs::rename(&temporary, out_path)
        .map_err(|error| format!("rename {}: {error}", out_path.display()))?;
    Ok(frames)
}

#[allow(clippy::too_many_arguments)]
fn render_series_outro(
    header: &Header,
    games: usize,
    score: [u32; 2],
    draws: u32,
    topouts: u32,
    total_turns: u32,
    total_tsd: [u32; 2],
    total_tst: [u32; 2],
    total_quad: [u32; 2],
    total_pc: [u32; 2],
    out_path: &Path,
    options: &SeriesRenderOptions,
) -> Result<u64, String> {
    let temporary = out_path.with_extension("tmp.mp4");
    let mut child = spawn_ffmpeg(&temporary, options.fps, options.width, options.height)?;
    let mut stdin = std::io::BufWriter::new(
        child
            .stdin
            .take()
            .ok_or_else(|| "ffmpeg stdin unavailable".to_string())?,
    );
    let mut canvas = Canvas::new(1280, 720);
    canvas.clear(BACKGROUND);
    let cx = 640;
    canvas.rect(140, 110, 1000, 500, PANEL);
    canvas.outline(140, 110, 1000, 500, 2, GRID);
    canvas.text_center(cx, 150, 4, "SERIES COMPLETE", GOLD);
    canvas.text_center(cx, 215, 2, &matchup_label(header), ACCENT);
    canvas.text_center(
        cx,
        275,
        4,
        &format!("P1 {}  -  {} P2", score[0], score[1]),
        TEXT,
    );
    canvas.text_center(
        cx,
        345,
        2,
        &format!(
            "GAMES: {}   TOPOUTS: {}   DRAWS: {}   TURNS: {}",
            games, topouts, draws, total_turns
        ),
        DIM,
    );
    canvas.rect(200, 392, 880, 2, GRID);
    canvas.text_center(
        cx,
        420,
        2,
        &format!(
            "P1  TSD {}   TST {}   QUAD {}   PC {}",
            total_tsd[0], total_tst[0], total_quad[0], total_pc[0]
        ),
        ACCENT,
    );
    canvas.text_center(
        cx,
        465,
        2,
        &format!(
            "P2  TSD {}   TST {}   QUAD {}   PC {}",
            total_tsd[1], total_tst[1], total_quad[1], total_pc[1]
        ),
        WARN,
    );
    canvas.text_center(
        cx,
        540,
        2,
        &format!(
            "TOTAL  TSD {}   TST {}   QUAD {}   PC {}",
            total_tsd[0] + total_tsd[1],
            total_tst[0] + total_tst[1],
            total_quad[0] + total_quad[1],
            total_pc[0] + total_pc[1]
        ),
        GOLD,
    );

    let frames = (options.outro_seconds * options.fps as f32).round() as u64;
    for _ in 0..frames {
        stdin
            .write_all(&canvas.data)
            .map_err(|error| format!("ffmpeg pipe: {error}"))?;
    }
    drop(stdin);
    let status = child
        .wait()
        .map_err(|error| format!("wait ffmpeg: {error}"))?;
    if !status.success() {
        return Err(format!("ffmpeg outro exited with {status}"));
    }
    std::fs::rename(&temporary, out_path)
        .map_err(|error| format!("rename {}: {error}", out_path.display()))?;
    Ok(frames)
}

fn concat_series_segments(list_path: &Path, out_path: &Path) -> Result<(), String> {
    let copy = Command::new("ffmpeg")
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
        ])
        .arg(list_path)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(out_path)
        .status()
        .map_err(|error| format!("spawn ffmpeg concat: {error}"))?;
    if copy.success() {
        return Ok(());
    }
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
        ])
        .arg(list_path)
        .args([
            "-an",
            "-c:v",
            "libx264",
            "-preset",
            "fast",
            "-crf",
            "20",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
        ])
        .arg(out_path)
        .status()
        .map_err(|error| format!("spawn ffmpeg concat re-encode: {error}"))?;
    if !status.success() {
        return Err("ffmpeg concat failed".into());
    }
    Ok(())
}

fn probe_video_duration(path: &Path) -> Option<f64> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

// ---------------------------------------------------------------------------
// Simulation snapshots
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct ColorLayer {
    pub(crate) cells: [[Option<PieceKind>; 40]; 10],
}

impl Default for ColorLayer {
    fn default() -> Self {
        Self {
            cells: [[None; 40]; 10],
        }
    }
}

impl ColorLayer {
    pub(crate) fn place(&mut self, kind: PieceKind, cells: &[(i32, i32); 4]) {
        for &(x, y) in cells {
            if (0..10).contains(&x) && (0..40).contains(&y) {
                self.cells[x as usize][y as usize] = Some(kind);
            }
        }
    }

    /// Removes `full` rows and shifts everything above them down.
    pub(crate) fn clear_rows(&mut self, full: &[usize]) {
        if full.is_empty() {
            return;
        }
        let mut next = [[None; 40]; 10];
        let mut destination = 0usize;
        for y in 0..40 {
            if full.contains(&y) {
                continue;
            }
            for (next_column, column) in next.iter_mut().zip(self.cells.iter()) {
                next_column[destination] = column[y];
            }
            destination += 1;
        }
        self.cells = next;
    }

    /// Garbage inserted at the bottom pushes the stack up by `rows`.
    fn shift_up(&mut self, rows: usize) {
        if rows == 0 {
            return;
        }
        let mut next = [[None; 40]; 10];
        for (next_column, column) in next.iter_mut().zip(self.cells.iter()) {
            next_column[rows..].copy_from_slice(&column[..40 - rows]);
        }
        self.cells = next;
    }
}

#[derive(Clone, Default)]
struct TechTracker {
    tsd: u32,
    tst: u32,
    quad: u32,
    pc: u32,
    last_clear: String,
    last_clear_age: u32,
}

#[derive(Clone)]
pub(crate) struct PlayerState {
    pub(crate) board: Board,
    pub(crate) colors: ColorLayer,
    pub(crate) hold: Option<PieceKind>,
    pub(crate) preview: Vec<PieceKind>,
    pub(crate) pending: u32,
    pub(crate) combo: u32,
    pub(crate) b2b: u32,
    pub(crate) sent_total: u32,
    pub(crate) received_total: u32,
    pub(crate) pieces: u32,
    pub(crate) lines: u32,
    pub(crate) attack_total: u32,
    pub(crate) think_ms: f64,
    pub(crate) pattern: Option<&'static str>,
    pub(crate) stack_style: Option<&'static str>,
    pub(crate) tsd_count: u32,
    pub(crate) tst_count: u32,
    pub(crate) quad_count: u32,
    pub(crate) pc_count: u32,
    pub(crate) last_clear: String,
    pub(crate) last_clear_age: u32,
}

#[derive(Clone)]
pub(crate) struct PlacementView {
    pub(crate) piece: PieceKind,
    pub(crate) cells: [(i32, i32); 4],
    pub(crate) spin: String,
    pub(crate) lines: u8,
    pub(crate) attack: u32,
    pub(crate) perfect_clear: bool,
    pub(crate) topped_out: bool,
    pub(crate) cleared_rows: Vec<usize>,
}

pub(crate) struct TurnSnapshot {
    pub(crate) turn: u32,
    pub(crate) before: [PlayerState; 2],
    pub(crate) after: [PlayerState; 2],
    pub(crate) placements: [Option<PlacementView>; 2],
}

pub(crate) struct Simulation {
    pub(crate) turns: Vec<TurnSnapshot>,
    pub(crate) result: Option<ResultRecord>,
}

fn board_patterns(
    board: &Board,
    hold: Option<PieceKind>,
    preview: &[PieceKind],
) -> (Option<&'static str>, Option<&'static str>) {
    let analysis = analyse(board);
    let t_available = preview.iter().filter(|&&p| p == PieceKind::T).count()
        + usize::from(hold == Some(PieceKind::T));
    let mg = analyse_midgame(board, &analysis.heights, &analysis.features, t_available);
    (
        mg.primary.map(MidgamePattern::ascii_name),
        mg.stack_style.map(MidgamePattern::ascii_name),
    )
}

fn format_clear_summary(
    perfect_clear: bool,
    spin: &str,
    lines: u8,
    attack: u32,
    topped_out: bool,
) -> String {
    let mut summary = String::new();
    if perfect_clear {
        if spin == "full" && lines == 3 {
            summary.push_str("TST + PC!");
        } else if spin == "full" && lines == 2 {
            summary.push_str("TSD + PC!");
        } else if lines == 4 {
            summary.push_str("QUAD + PC!");
        } else {
            summary.push_str("PERFECT CLEAR!");
        }
    } else if lines > 0 && spin == "full" {
        summary.push_str("T-SPIN ");
        summary.push_str(line_name(lines));
    } else if lines > 0 && spin == "mini" {
        summary.push_str("T-SPIN MINI ");
        summary.push_str(line_name(lines));
    } else if lines > 0 {
        summary.push_str(line_name(lines));
    }
    if attack > 0 {
        summary.push_str(&format!(" +{attack}"));
    }
    if topped_out {
        if !summary.is_empty() {
            summary.push(' ');
        }
        summary.push_str("TOP OUT");
    }
    summary
}

fn player_state(
    engine: &mut Engine,
    slot: usize,
    colors: &ColorLayer,
    think_ms: f64,
    tracker: &TechTracker,
) -> PlayerState {
    let player = &mut engine.players[slot];
    let board = player.game.board().clone();
    let hold = player.game.held_piece();
    let preview = player.game.preview(5);
    let (pattern, stack_style) = board_patterns(&board, hold, &preview);
    PlayerState {
        board,
        colors: colors.clone(),
        hold,
        preview,
        pending: player.garbage.queue_total(),
        combo: player.scoring.state.combo,
        b2b: player.scoring.state.b2b_streak,
        sent_total: player.sent_total(),
        received_total: player.received_total(),
        pieces: player.game.stats().pieces_placed,
        lines: player.game.stats().lines_cleared,
        attack_total: player.attack_total,
        think_ms,
        pattern,
        stack_style,
        tsd_count: tracker.tsd,
        tst_count: tracker.tst,
        quad_count: tracker.quad,
        pc_count: tracker.pc,
        last_clear: tracker.last_clear.clone(),
        last_clear_age: tracker.last_clear_age,
    }
}

pub(crate) fn full_rows(board: &Board, cells: &[(i32, i32); 4]) -> Vec<usize> {
    let mut masks = [0u16; 40];
    for (y, mask) in masks.iter_mut().enumerate() {
        *mask = board.row(y);
    }
    for &(x, y) in cells {
        if (0..10).contains(&x) && (0..40).contains(&y) {
            masks[y as usize] |= 1u16 << x;
        }
    }
    (0..40)
        .filter(|&y| masks[y] == intetrigence_core::FULL_ROW)
        .collect()
}

fn simulate(
    records: &[ReplayRecord],
    header: &Header,
    max_turns: Option<u32>,
) -> Result<Simulation, String> {
    let mut engine = replay::engine_from_header(header);
    let mut colors: [ColorLayer; 2] = [ColorLayer::default(), ColorLayer::default()];
    let mut trackers: [TechTracker; 2] = [TechTracker::default(), TechTracker::default()];
    let mut turns = Vec::new();
    let mut result = None;
    let mut index = 1;
    while index < records.len() {
        match &records[index] {
            ReplayRecord::Garbage(garbage) if garbage.from == 2 => {
                if garbage.to <= 1 {
                    engine.players[garbage.to as usize]
                        .garbage
                        .receive(garbage.amount, garbage.arrival_frame);
                }
                index += 1;
            }
            ReplayRecord::Turn(turn) => {
                if let Some(limit) = max_turns {
                    if turn.t >= limit {
                        break;
                    }
                }
                engine.turn = turn.t;
                engine.begin_turn();
                for tracker in &mut trackers {
                    if !tracker.last_clear.is_empty() {
                        tracker.last_clear_age = tracker.last_clear_age.saturating_add(1);
                    }
                }
                let think = [
                    turn.placements
                        .iter()
                        .find(|placement| placement.slot == 0)
                        .map(|placement| placement.think_ms)
                        .unwrap_or(0.0),
                    turn.placements
                        .iter()
                        .find(|placement| placement.slot == 1)
                        .map(|placement| placement.think_ms)
                        .unwrap_or(0.0),
                ];
                let before = [
                    player_state(&mut engine, 0, &colors[0], think[0], &trackers[0]),
                    player_state(&mut engine, 1, &colors[1], think[1], &trackers[1]),
                ];
                let mut placements: [Option<PlacementView>; 2] = [None, None];
                for placement in &turn.placements {
                    let slot = placement.slot as usize;
                    if slot >= 2 {
                        return Err(format!("t{}: slot {slot} out of range", turn.t));
                    }
                    let kind = replay::parse_piece(&placement.piece)
                        .ok_or_else(|| format!("t{}: bad piece {:?}", turn.t, placement.piece))?;
                    let rotation = Rotation::from_u8(placement.rotation).ok_or_else(|| {
                        format!("t{}: bad rotation {}", turn.t, placement.rotation)
                    })?;
                    let target =
                        PlacementTarget::from_core(kind, rotation, placement.x, placement.y);
                    let claimed = placement
                        .claimed_spin
                        .as_deref()
                        .and_then(replay::parse_spin);
                    let cleared = full_rows(&before[slot].board, &target.cells);
                    let applied = engine
                        .apply(slot, &target, claimed)
                        .map_err(|error| format!("t{} slot{slot}: {error}", turn.t))?;
                    colors[slot].place(kind, &target.cells);
                    colors[slot].clear_rows(&cleared);
                    colors[slot].shift_up(applied.inserted.len());
                    if applied.perfect_clear {
                        trackers[slot].pc += 1;
                    }
                    if applied.spin == SpinType::Full {
                        match applied.lines {
                            2 => trackers[slot].tsd += 1,
                            3 => trackers[slot].tst += 1,
                            _ => {}
                        }
                    } else if applied.lines == 4 {
                        trackers[slot].quad += 1;
                    }
                    let spin_str = replay::spin_name(applied.spin);
                    let summary = format_clear_summary(
                        applied.perfect_clear,
                        spin_str,
                        applied.lines,
                        applied.attack_total,
                        applied.topped_out,
                    );
                    if !summary.is_empty() {
                        trackers[slot].last_clear = summary;
                        trackers[slot].last_clear_age = 0;
                    }
                    placements[slot] = Some(PlacementView {
                        piece: kind,
                        cells: target.cells,
                        spin: spin_str.to_string(),
                        lines: applied.lines,
                        attack: applied.attack_total,
                        perfect_clear: applied.perfect_clear,
                        topped_out: applied.topped_out,
                        cleared_rows: cleared,
                    });
                }
                index += 1;
                // Garbage packets sent by this turn.
                while let Some(ReplayRecord::Garbage(_)) = records.get(index) {
                    index += 1;
                }
                // Hash check: this is the renderer's own guarantee.
                match records.get(index) {
                    Some(ReplayRecord::Hash(hash)) => {
                        let actual = [
                            board_hash(engine.players[0].game.board()),
                            board_hash(engine.players[1].game.board()),
                        ];
                        if hash.boards != actual {
                            return Err(format!(
                                "t{} hash mismatch: recorded {:?}, recomputed {:?}",
                                turn.t, hash.boards, actual
                            ));
                        }
                        index += 1;
                    }
                    _ => return Err(format!("t{}: missing hash record", turn.t)),
                }
                let after = [
                    player_state(&mut engine, 0, &colors[0], think[0], &trackers[0]),
                    player_state(&mut engine, 1, &colors[1], think[1], &trackers[1]),
                ];
                turns.push(TurnSnapshot {
                    turn: turn.t,
                    before,
                    after,
                    placements,
                });
            }
            ReplayRecord::Result(record) => {
                result = Some(record.clone());
                index += 1;
            }
            _ => index += 1,
        }
    }
    Ok(Simulation { turns, result })
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

pub(crate) const BACKGROUND: [u8; 3] = [14, 16, 24];
pub(crate) const PANEL: [u8; 3] = [24, 27, 38];
pub(crate) const GRID: [u8; 3] = [38, 42, 56];
pub(crate) const TEXT: [u8; 3] = [226, 232, 240];
pub(crate) const DIM: [u8; 3] = [132, 142, 160];
pub(crate) const ACCENT: [u8; 3] = [90, 200, 250];
pub(crate) const WARN: [u8; 3] = [240, 120, 90];
pub(crate) const GOLD: [u8; 3] = [250, 210, 75];
pub(crate) const GREEN: [u8; 3] = [90, 220, 140];
pub(crate) const GARBAGE: [u8; 3] = [120, 122, 132];

fn slot_display_name(header: &Header, slot: usize) -> String {
    let raw0 = header.slots.get("0").map(String::as_str).unwrap_or("slot 0");
    let raw1 = header.slots.get("1").map(String::as_str).unwrap_or("slot 1");
    let raw = if slot == 0 { raw0 } else { raw1 };
    let clean = raw.replace('_', "-").to_uppercase();
    if raw0 == raw1 {
        format!("P{} {clean}", slot + 1)
    } else {
        clean
    }
}

fn matchup_label(header: &Header) -> String {
    let raw0 = header.slots.get("0").map(String::as_str).unwrap_or("P1");
    let raw1 = header.slots.get("1").map(String::as_str).unwrap_or("P2");
    let clean0 = raw0.replace('_', "-").to_uppercase();
    let clean1 = raw1.replace('_', "-").to_uppercase();
    if clean0 == clean1 {
        format!("{clean0} SELF-PLAY")
    } else {
        format!("{clean0} VS {clean1}")
    }
}

pub(crate) fn piece_color(kind: PieceKind) -> [u8; 3] {
    match kind {
        PieceKind::I => [40, 210, 220],
        PieceKind::O => [230, 220, 60],
        PieceKind::T => [170, 90, 230],
        PieceKind::S => [70, 200, 90],
        PieceKind::Z => [230, 80, 80],
        PieceKind::J => [70, 120, 235],
        PieceKind::L => [240, 150, 50],
    }
}

fn dim(color: [u8; 3], factor: f32) -> [u8; 3] {
    [
        (color[0] as f32 * factor) as u8,
        (color[1] as f32 * factor) as u8,
        (color[2] as f32 * factor) as u8,
    ]
}

pub(crate) struct Canvas {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl Canvas {
    pub(crate) fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            data: vec![0; width * height * 3],
        }
    }

    pub(crate) fn clear(&mut self, color: [u8; 3]) {
        for pixel in self.data.chunks_exact_mut(3) {
            pixel.copy_from_slice(&color);
        }
    }
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.data
    }

    pub(crate) fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: [u8; 3]) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0) as usize;
        let y0 = y.max(0) as usize;
        let x1 = (x + w).min(self.width as i32).max(0) as usize;
        let y1 = (y + h).min(self.height as i32).max(0) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for py in y0..y1 {
            let row_start = (py * self.width + x0) * 3;
            let row_end = (py * self.width + x1) * 3;
            for pixel in self.data[row_start..row_end].chunks_exact_mut(3) {
                pixel.copy_from_slice(&color);
            }
        }
    }

    fn outline(&mut self, x: i32, y: i32, w: i32, h: i32, thickness: i32, color: [u8; 3]) {
        self.rect(x, y, w, thickness, color);
        self.rect(x, y + h - thickness, w, thickness, color);
        self.rect(x, y, thickness, h, color);
        self.rect(x + w - thickness, y, thickness, h, color);
    }

    pub(crate) fn blend(&mut self, x: i32, y: i32, w: i32, h: i32, color: [u8; 3], alpha: f32) {
        let alpha = alpha.clamp(0.0, 1.0);
        let x0 = x.max(0) as usize;
        let y0 = y.max(0) as usize;
        let x1 = (x + w).min(self.width as i32).max(0) as usize;
        let y1 = (y + h).min(self.height as i32).max(0) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let inv = 1.0 - alpha;
        let t0 = color[0] as f32 * alpha;
        let t1 = color[1] as f32 * alpha;
        let t2 = color[2] as f32 * alpha;
        for py in y0..y1 {
            let row_start = (py * self.width + x0) * 3;
            let row_end = (py * self.width + x1) * 3;
            for pixel in self.data[row_start..row_end].chunks_exact_mut(3) {
                pixel[0] = (pixel[0] as f32 * inv + t0) as u8;
                pixel[1] = (pixel[1] as f32 * inv + t1) as u8;
                pixel[2] = (pixel[2] as f32 * inv + t2) as u8;
            }
        }
    }

    pub(crate) fn text(&mut self, x: i32, y: i32, scale: i32, text: &str, color: [u8; 3]) {
        let mut cursor = x;
        for c in text.chars() {
            if let Some(glyph) = font::glyph(c) {
                for (row, bits) in glyph.iter().enumerate() {
                    for col in 0..5 {
                        if bits & (1 << (4 - col)) != 0 {
                            self.rect(
                                cursor + col * scale,
                                y + row as i32 * scale,
                                scale,
                                scale,
                                color,
                            );
                        }
                    }
                }
            }
            cursor += 6 * scale;
        }
    }

    pub(crate) fn text_right(
        &mut self,
        right: i32,
        y: i32,
        scale: i32,
        text: &str,
        color: [u8; 3],
    ) {
        let width = font::text_width(text, scale as u32) as i32;
        self.text(right - width, y, scale, text, color);
    }

    pub(crate) fn text_center(
        &mut self,
        center_x: i32,
        y: i32,
        scale: i32,
        text: &str,
        color: [u8; 3],
    ) {
        let width = font::text_width(text, scale as u32) as i32;
        self.text(center_x - width / 2, y, scale, text, color);
    }
}

/// Draws a piece in a 4x4 mini grid at `(x, y)` with `cell` pixels per cell.
fn mini_piece(canvas: &mut Canvas, x: i32, y: i32, cell: i32, kind: PieceKind, color: [u8; 3]) {
    let cells = kind.cells(Rotation::Zero);
    let min_x = cells.iter().map(|cell| cell.0).min().unwrap_or(0);
    let max_x = cells.iter().map(|cell| cell.0).max().unwrap_or(0);
    let min_y = cells.iter().map(|cell| cell.1).min().unwrap_or(0);
    let max_y = cells.iter().map(|cell| cell.1).max().unwrap_or(0);
    let width = max_x - min_x + 1;
    let height = max_y - min_y + 1;
    let offset_x = (4 - width) / 2;
    let offset_y = (4 - height) / 2;
    for &(cx, cy) in &cells {
        let px = x + (cx - min_x + offset_x) * cell;
        let py = y + (3 - (cy - min_y + offset_y)) * cell;
        canvas.rect(px, py, cell - 1, cell - 1, color);
    }
}

pub(crate) struct DrawContext<'a> {
    pub(crate) header: &'a Header,
    pub(crate) options: &'a RenderOptions,
    pub(crate) result: Option<&'a ResultRecord>,
    pub(crate) series: Option<&'a SeriesContext>,
}

impl DrawContext<'_> {
    pub(crate) fn draw_title_card(&self, canvas: &mut Canvas) {
        canvas.clear(BACKGROUND);
        let cx = 640;
        canvas.rect(180, 140, 920, 440, PANEL);
        canvas.outline(180, 140, 920, 440, 2, GRID);
        if let Some(series) = self.series {
            canvas.text_center(
                cx,
                190,
                5,
                &format!("GAME {:02} / {:02}", series.game_index + 1, series.total_games),
                TEXT,
            );
            canvas.text_center(
                cx,
                275,
                3,
                &format!("SCORE  P1 {} - {} P2", series.score_before[0], series.score_before[1]),
                GOLD,
            );
        } else {
            canvas.text_center(cx, 210, 4, "MATCH REPLAY", TEXT);
        }
        canvas.text_center(cx, 355, 2, &matchup_label(self.header), ACCENT);
        canvas.text_center(
            cx,
            405,
            2,
            &format!(
                "SEED {}   SHEET {}   {}",
                self.header.seed, self.header.sheet, self.header.profile
            )
            .to_uppercase(),
            DIM,
        );
        canvas.text_center(
            cx,
            475,
            1,
            "HONEY CUP / STRAY CANNON / PC-DPC / MIDGAME TEMPLATES AND DONATIONS",
            DIM,
        );
        canvas.text_center(cx, 505, 1, "VERIFIED TETR.IO S2 REPLAY", GREEN);
    }

    pub(crate) fn draw_turn(
        &self,
        canvas: &mut Canvas,
        snapshot: &TurnSnapshot,
        next: Option<&TurnSnapshot>,
        frame: u64,
        frames_per_turn: u64,
    ) {
        canvas.clear(BACKGROUND);
        self.draw_header(canvas, snapshot.turn);
        let cell = 24;
        let board_y = 96;
        let left_x = 56;
        let right_x = 984;
        for slot in 0..2 {
            let x = if slot == 0 { left_x } else { right_x };
            self.draw_player(
                canvas,
                slot,
                x,
                board_y,
                cell,
                snapshot,
                next,
                frame,
                frames_per_turn,
            );
        }
        self.draw_footer(canvas, snapshot, frame, frames_per_turn);
    }

    fn draw_header(&self, canvas: &mut Canvas, turn: u32) {
        let title = if let Some(series) = self.series {
            format!(
                "GAME {:02}/{:02}  SEED {}  SHEET {}",
                series.game_index + 1,
                series.total_games,
                self.header.seed,
                self.header.sheet
            )
            .to_uppercase()
        } else {
            format!(
                "SEED {}   SHEET {}   {}",
                self.header.seed, self.header.sheet, self.header.profile
            )
            .to_uppercase()
        };
        canvas.text(24, 20, 2, &title, TEXT);
        if let Some(series) = self.series {
            canvas.text_center(
                640,
                20,
                2,
                &format!("P1 {} - {} P2", series.score_before[0], series.score_before[1]),
                GOLD,
            );
        }
        canvas.text_right(1256, 20, 2, &matchup_label(self.header), ACCENT);
        canvas.rect(24, 52, 1232, 2, GRID);
        let _ = turn;
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_player(
        &self,
        canvas: &mut Canvas,
        slot: usize,
        x: i32,
        y: i32,
        cell: i32,
        snapshot: &TurnSnapshot,
        next: Option<&TurnSnapshot>,
        frame: u64,
        frames_per_turn: u64,
    ) {
        let name = slot_display_name(self.header, slot);
        let placement = snapshot.placements[slot].as_ref();
        let fall_frames = (frames_per_turn * 2 / 3).max(1);
        let lock_frames = (frames_per_turn / 6).max(1);
        let lock_end = fall_frames + lock_frames;
        let (state, phase) = if frame >= lock_end {
            (&snapshot.after[slot], 2)
        } else {
            (
                &snapshot.before[slot],
                if frame < fall_frames { 0 } else { 1 },
            )
        };
        canvas.text(
            x,
            y - 28,
            2,
            &name,
            if slot == 0 { ACCENT } else { WARN },
        );
        // Board frame and cells.
        canvas.rect(x - 4, y - 4, cell * 10 + 8, cell * 20 + 8, PANEL);
        for by in 0..20 {
            for bx in 0..10 {
                let px = x + bx * cell;
                let py = y + (19 - by) * cell;
                let color = match state.board.cell(bx as usize, by as usize) {
                    Cell::Empty => BACKGROUND,
                    Cell::Garbage => GARBAGE,
                    Cell::Block => state.colors.cells[bx as usize][by as usize]
                        .map(piece_color)
                        .unwrap_or([90, 96, 112]),
                };
                canvas.rect(px, py, cell - 1, cell - 1, color);
            }
        }
        canvas.outline(x - 4, y - 4, cell * 10 + 8, cell * 20 + 8, 2, GRID);
        // Falling / locked piece and ghost.
        if let Some(placement) = placement {
            if phase < 2 {
                let ghost = dim(piece_color(placement.piece), 0.45);
                for &(cx, cy) in &placement.cells {
                    if (0..10).contains(&cx) && (0..20).contains(&cy) {
                        let px = x + cx * cell;
                        let py = y + (19 - cy) * cell;
                        canvas.outline(px + 2, py + 2, cell - 5, cell - 5, 2, ghost);
                    }
                }
            }
            let (draw_cells, bright) = match phase {
                0 => {
                    let start_y =
                        (placement.cells.iter().map(|cell| cell.1).max().unwrap_or(0) + 8).min(20);
                    let final_y = placement.cells.iter().map(|cell| cell.1).max().unwrap_or(0);
                    let progress = frame as f32 / fall_frames as f32;
                    let shift = ((start_y - final_y) as f32 * (1.0 - progress)).round() as i32;
                    let mut shifted = placement.cells;
                    for cell in &mut shifted {
                        cell.1 += shift;
                    }
                    (shifted, false)
                }
                1 => (placement.cells, true),
                _ => (placement.cells, false),
            };
            if phase < 2 {
                let color = piece_color(placement.piece);
                for &(cx, cy) in &draw_cells {
                    if (0..10).contains(&cx) && (0..20).contains(&cy) {
                        let px = x + cx * cell;
                        let py = y + (19 - cy) * cell;
                        canvas.rect(px, py, cell - 1, cell - 1, color);
                        if bright {
                            canvas.blend(px, py, cell - 1, cell - 1, [255, 255, 255], 0.35);
                        }
                    }
                }
            }
            // Flash the rows this placement cleared.
            if phase == 1 {
                for &row in &placement.cleared_rows {
                    if row < 20 {
                        let py = y + (19 - row as i32) * cell;
                        canvas.blend(x, py, cell * 10, cell - 1, [255, 255, 255], 0.45);
                    }
                }
            }
        } else if phase == 2 {
            // Next piece waiting at spawn.
            if let Some(next) = next {
                if let Some(next_placement) = next.placements[slot].as_ref() {
                    let color = dim(piece_color(next_placement.piece), 0.8);
                    let spawn = crate::movegen::spawn_state(next_placement.piece);
                    for spawn_cell in spawn.cells() {
                        if (0..10).contains(&spawn_cell.0) && (0..20).contains(&spawn_cell.1) {
                            let px = x + spawn_cell.0 * cell;
                            let py = y + (19 - spawn_cell.1) * cell;
                            canvas.rect(px, py, cell - 1, cell - 1, color);
                        }
                    }
                }
            }
        }
        // Pending garbage bar on the inner side of the board.
        let bar_x = if slot == 0 {
            x + cell * 10 + 10
        } else {
            x - 20
        };
        canvas.rect(bar_x, y, 10, cell * 20, PANEL);
        let pending = state.pending.min(20);
        for index in 0..pending {
            let py = y + (19 - index as i32) * cell;
            canvas.rect(bar_x, py, 10, cell - 1, WARN);
        }
        canvas.text(bar_x - 2, y + cell * 20 + 6, 1, "GARBAGE", DIM);
        // Center panel for this player (280x488, y=92..580).
        let panel_x = if slot == 0 { 340 } else { 660 };
        let panel_width = 280;
        canvas.rect(panel_x, y - 4, panel_width, cell * 20 + 8, PANEL);
        canvas.outline(panel_x, y - 4, panel_width, cell * 20 + 8, 1, GRID);
        canvas.text(panel_x + 10, y + 6, 1, "HOLD", DIM);
        if let Some(hold) = state.hold {
            mini_piece(canvas, panel_x + 10, y + 20, 12, hold, piece_color(hold));
        }
        canvas.text(panel_x + 70, y + 6, 1, "NEXT", DIM);
        for (index, kind) in state.preview.iter().take(5).enumerate() {
            mini_piece(
                canvas,
                panel_x + 70 + index as i32 * 42,
                y + 20,
                10,
                *kind,
                piece_color(*kind),
            );
        }
        canvas.rect(panel_x + 10, y + 74, panel_width - 20, 1, GRID);

        // Two-column compact stats grid.
        let app = if state.pieces > 0 {
            format!("{:.2}", state.attack_total as f64 / state.pieces as f64)
        } else {
            "0.00".to_string()
        };
        let rows = [
            (("B2B", state.b2b.to_string()), ("COMBO", state.combo.to_string())),
            (
                ("ATTACK", state.attack_total.to_string()),
                ("SENT", state.sent_total.to_string()),
            ),
            (
                ("RECV", state.received_total.to_string()),
                ("PENDING", state.pending.to_string()),
            ),
            (
                ("LINES", state.lines.to_string()),
                ("PIECES", state.pieces.to_string()),
            ),
            (("APP", app), ("THINK", format!("{:.0}MS", state.think_ms))),
        ];
        let mut sy = y + 84;
        for ((l0, v0), (l1, v1)) in rows {
            canvas.text(panel_x + 12, sy, 1, l0, DIM);
            canvas.text(panel_x + 12, sy + 10, 2, &v0, TEXT);
            canvas.text(panel_x + 148, sy, 1, l1, DIM);
            canvas.text(panel_x + 148, sy + 10, 2, &v1, TEXT);
            sy += 36;
        }

        // Clear / move callout (current lock or recent clear).
        canvas.rect(panel_x + 10, y + 266, panel_width - 20, 1, GRID);
        canvas.text(panel_x + 12, y + 275, 1, "CLEAR / MOVE", DIM);
        let current_summary = placement.map(|p| {
            format_clear_summary(p.perfect_clear, &p.spin, p.lines, p.attack, p.topped_out)
        });
        let (clear_text, clear_color) = match current_summary.as_deref() {
            Some(s) if !s.is_empty() && phase >= 1 => {
                let color = if s.contains("PC!") || s.contains("PERFECT") || s.contains("TRIPLE") {
                    GOLD
                } else if s.contains("T-SPIN") || s.contains("QUAD") {
                    ACCENT
                } else if s.contains("TOP OUT") {
                    WARN
                } else {
                    TEXT
                };
                (s, color)
            }
            _ if !state.last_clear.is_empty() && state.last_clear_age <= 3 => {
                let color = if state.last_clear_age == 0 {
                    if state.last_clear.contains("PC!")
                        || state.last_clear.contains("PERFECT")
                        || state.last_clear.contains("TRIPLE")
                    {
                        GOLD
                    } else {
                        ACCENT
                    }
                } else {
                    DIM
                };
                (state.last_clear.as_str(), color)
            }
            _ => ("-", DIM),
        };
        let clear_scale = if clear_text.len() <= 21 { 2 } else { 1 };
        canvas.text(panel_x + 12, y + 290, clear_scale, clear_text, clear_color);

        // Live midgame template / donation & stacking style readout.
        canvas.rect(panel_x + 10, y + 318, panel_width - 20, 1, GRID);
        canvas.text(panel_x + 12, y + 327, 1, "BOARD PATTERN", DIM);
        let (pat_text, pat_color) = match state.pattern {
            Some(name) => (name, GREEN),
            None => ("-", DIM),
        };
        let pat_scale = if pat_text.len() <= 21 { 2 } else { 1 };
        canvas.text(panel_x + 12, y + 342, pat_scale, pat_text, pat_color);

        canvas.text(panel_x + 12, y + 368, 1, "STACK STYLE", DIM);
        let (stack_text, stack_color) = match state.stack_style {
            Some(name) => (name, TEXT),
            None => ("-", DIM),
        };
        canvas.text(panel_x + 12, y + 383, 2, stack_text, stack_color);

        // Cumulative human technique counters.
        canvas.rect(panel_x + 10, y + 412, panel_width - 20, 1, GRID);
        canvas.text(panel_x + 12, y + 422, 1, "TECHNIQUES", DIM);
        canvas.text(
            panel_x + 12,
            y + 437,
            2,
            &format!("TSD {}", state.tsd_count),
            ACCENT,
        );
        canvas.text(
            panel_x + 148,
            y + 437,
            2,
            &format!("TST {}", state.tst_count),
            GOLD,
        );
        canvas.text(
            panel_x + 12,
            y + 459,
            2,
            &format!("QUAD {}", state.quad_count),
            TEXT,
        );
        canvas.text(
            panel_x + 148,
            y + 459,
            2,
            &format!("PC {}", state.pc_count),
            if state.pc_count > 0 { GOLD } else { DIM },
        );
    }

    fn draw_footer(
        &self,
        canvas: &mut Canvas,
        snapshot: &TurnSnapshot,
        frame: u64,
        frames_per_turn: u64,
    ) {
        let total = self
            .result
            .map(|result| result.turns)
            .unwrap_or(snapshot.turn + 1);
        canvas.rect(24, 606, 1232, 2, GRID);
        canvas.text(
            24,
            620,
            2,
            &format!("TURN {} / {}", snapshot.turn + 1, total),
            TEXT,
        );
        let seconds = (snapshot.turn as f64 * frames_per_turn as f64 + frame as f64)
            / self.options.fps as f64;
        canvas.text(24, 654, 1, &format!("{:.1} S", seconds), DIM);
        let pps = self.options.fps as f64 / frames_per_turn as f64;
        canvas.text_center(
            640,
            626,
            2,
            &format!("PLAYBACK {:.1} PPS", pps),
            DIM,
        );
        canvas.text_right(1256, 620, 2, &format!("{} FPS", self.options.fps), DIM);
        let label = if self.header.protocol == "s2-bot-lab" {
            "S2 LAB RECORD"
        } else {
            "VERIFIED REPLAY"
        };
        canvas.text_right(1256, 654, 1, label, DIM);
    }

    pub(crate) fn draw_end_card(&self, canvas: &mut Canvas, frame: u64, total: u64) {
        canvas.clear(BACKGROUND);
        let width = self.options.width as i32;
        let height = self.options.height as i32;
        let fade = (frame as f32 / 30.0).clamp(0.0, 1.0);
        canvas.blend(0, 0, width, height, [0, 0, 0], 0.55 + 0.25 * fade);
        let (winner_text, reason_text) = match self.result {
            Some(result) => {
                let winner = match result.winner {
                    Some(0) => slot_display_name(self.header, 0),
                    Some(1) => slot_display_name(self.header, 1),
                    _ => "DRAW".into(),
                };
                let reason = if result.reason == "Forfeit" {
                    match result.forfeit_cause {
                        Some(ForfeitCause::Vision) => "FORFEIT (VISION)".to_string(),
                        Some(ForfeitCause::Other) => "FORFEIT (OTHER)".to_string(),
                        Some(ForfeitCause::Unknown) => "FORFEIT (UNKNOWN)".to_string(),
                        None => "FORFEIT".to_string(),
                    }
                } else if result.reason == "TurnCap" {
                    "TURN CAP".to_string()
                } else {
                    result.reason.to_uppercase()
                };
                (format!("WINNER: {winner}"), reason)
            }
            None => ("NO RESULT RECORD".to_string(), "-".to_string()),
        };
        let center = width / 2;
        if let Some(series) = self.series {
            canvas.text_center(
                center,
                110,
                2,
                &format!("GAME {:02} / {:02}", series.game_index + 1, series.total_games),
                DIM,
            );
        }
        canvas.text_center(center, 155, 4, "GAME OVER", WARN);
        canvas.text_center(center, 235, 3, &winner_text, TEXT);
        canvas.text_center(center, 300, 2, &format!("REASON: {reason_text}"), ACCENT);
        if let Some(series) = self.series {
            canvas.text_center(
                center,
                345,
                3,
                &format!("SERIES  P1 {} - {} P2", series.score_after[0], series.score_after[1]),
                GOLD,
            );
        }
        if let Some(result) = self.result {
            canvas.text_center(center, 410, 2, &format!("TURNS: {}", result.turns), TEXT);
            if result.per_player.len() >= 2 {
                let left = &result.per_player[0];
                let right = &result.per_player[1];
                let line = format!(
                    "ATTACK {} VS {}   RECV {} VS {}   LINES {} VS {}",
                    left.attack_total,
                    right.attack_total,
                    left.received_total,
                    right.received_total,
                    left.lines_cleared,
                    right.lines_cleared
                );
                canvas.text_center(center, 455, 2, &line, DIM);
            }
        }
        canvas.text_center(
            center,
            515,
            2,
            &format!(
                "SEED {}  SHEET {}  {}",
                self.header.seed, self.header.sheet, self.header.profile
            )
            .to_uppercase(),
            DIM,
        );
        let _ = total;
    }
}

fn line_name(lines: u8) -> &'static str {
    match lines {
        0 => "",
        1 => "SINGLE",
        2 => "DOUBLE",
        3 => "TRIPLE",
        4 => "QUAD",
        _ => "CLEAR",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_layer_clears_and_shifts() {
        let mut layer = ColorLayer::default();
        layer.place(PieceKind::T, &[(0, 0), (1, 0), (2, 0), (1, 1)]);
        layer.clear_rows(&[0]);
        assert_eq!(layer.cells[1][0], Some(PieceKind::T));
        assert_eq!(layer.cells[0][0], None);
        layer.shift_up(1);
        assert_eq!(layer.cells[1][1], Some(PieceKind::T));
    }

    #[test]
    fn full_rows_detects_a_completed_row() {
        let mut board = Board::new();
        board.set_row(0, 0b1111111110);
        let rows = full_rows(&board, &[(0, 0), (0, 1), (0, 2), (0, 3)]);
        assert_eq!(rows, vec![0]);
    }
}
