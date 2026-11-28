# Human-Reference AI 設計・テンプレート仕様

本ドキュメントは、`intetrigence` を「SOTA（超人的な深読み）特化」から **人間が実戦で真似でき、見て学べる対戦テトリス AI** へ拡張したアーキテクチャと検証基準を記録する。

> 従来の SOTA 向け作業状態（未コミット差分含む）は `backup/sota-wip` ブランチに保存されており、`Weights::default()` や `--bot search` の既存挙動は変更していない。

---

## 1. 全体パイプライン（`HumanAdvisor`）

[`crates/bot/src/advisor.rs`](../crates/bot/src/advisor.rs) の `HumanAdvisor` が毎手、以下の優先順位で合法手を決定し、日本語の戦略・パターン解説ラベルと読み筋（PV）を付与する。

1. **防衛・キャンセル判定**: 滞留ゴミ（既定 `incoming >= 6`）、予測高さ（`height + arrived >= 15`）、または盤面へのゴミ挿入を検知すると、進行中の開幕・DPC・PC プランを安全に中断し、中盤探索（掘り・掘りドネイト・相殺）へ切り替える。
2. **Exact Perfect Clear Solver（[`crates/bot/src/pc_solver.rs`](../crates/bot/src/pc_solver.rs)）**:
   - 盤面が低く（高さ ≤ 5）、可視キュー＋ホールドで全消し可能な場合、`intetrigence-core` + `Movegen` を直接使った厳密探索で PC 解を発見する。
   - 火力優先順位: **TST+PC > TSD+PC > Quad+PC > TSS/TSM+PC > 通常 PC**。
3. **7 種 DPC エンジン（[`crates/bot/src/dpc.rs`](../crates/bot/src/dpc.rs)）**:
   - 8 ライン PC 直後（`pieces_placed % 7 == 6`、余り 1 ミノ）に空盤面から自動起動。
   - 余りミノ全 7 種（O / I / S / Z / J / L / T）＋左右反転の計 22 セットアップを収録。1 巡目（8 ミノ）で T-Spin 基盤を構築し、2 巡目（7 ミノ）を `pc_solver` で 6 ライン PC として解決 → 余り 0 ミノの空盤面へ復帰。
4. **開幕テンプレブック（[`crates/bot/src/opener.rs`](../crates/bot/src/opener.rs)）**:
   - 空盤面・余り 0 ミノ（`pieces_placed % 7 == 0`）で起動。
   - **はちみつ砲（Honey Cup）**、**伯父蜜砲（OJI Honey Cup）**、**迷走砲（Stray Cannon）** の 1 巡目・2 巡目（左右反転込み全 46 ステージ）を収録。
   - 5,040 通り（7! 全 1 巡目ツモ順）に対して **5,040 / 5,040（100.00%）カバー**（実戦準拠の NEXT 5＋袋残り 1 ミノ推論でも 100.00%）。
   - 2 巡目 TST 発火後、自動的に 3 巡目の `pc_solver`（TSD + 8 ライン PC）へ接続し、そのまま DPC ループへ繋がる。
5. **中盤テンプレ・ドネイト強化ビーム探索（[`crates/bot/src/midgame.rs`](../crates/bot/src/midgame.rs), [`crates/bot/src/eval.rs`](../crates/bot/src/eval.rs)）**:
   - `Weights::human_reference()` を用いたビーム探索。 B2B・REN・ホールド・盤面の高さが異なる候補を一部の枠に残し、攻撃と掘りの複数の読み筋を比較する。
   - 全リーフで **マルチ T-Spin 仮想カットアウト（最大 3 連撃まで連鎖シミュレーション）** と **Clean Donation 穴ペナルティ免除** を実行。

---

## 2. ハルシネーション防止と検証規律

すべてのテンプレート座標・中盤盤面パターンは一次資料（HardDrop Wiki の `Honey_Cup` / `OJI_Honey_Cup` / `Stray_Cannon` / `DPC Setups` / 各中盤テンプレページ、および `four.lol`）から直接抽出し、**全件を `intetrigence-core` + `Movegen` の実機ユニットテストで検証済み**：

- 開幕全 46 ステージ：スポーンからの SRS+/180° 到達性、2 巡目 `SpinType::Full` 3 行消し（TST）成立、5,040 通り 100% カバーをテスト固定。
- DPC 全 22 セットアップ：スポーンからの到達性、途中ライン消去（MKO-SPC / OSZ ボール DPC）含む T-Spin 成立、残盤面からの `pc_solver` 6 ライン PC 解決をテスト固定。
- 中盤テンプレ・ドネイト全 15 テスト：HardDrop 実盤面フィクスチャで認識分類と実 `Movegen` 連続 T-Spin 発火、および密閉された汚い穴の非誤認をテスト固定。

### 収録している中盤テンプレ・ドネイト一覧

- **3 連 T-Spin 砲**: キングクリムゾン (`TST→STSD`)、トリニティ (`TSD×3` / `STD`)
- **2 連 T-Spin 砲**: 中盤 DT 砲 (`TSD→TST`)、中盤 TD / C-Spin / BT (`TST→TSD`)、STSD (`TSD×2`)、インペリアルクロス (`Hurdle TSD→TSD`)、フラクタル (`2段TSD`)、カットコピー / 千鳥格子 (`落下合体2連TSD`)、よしひろ SD (`TSS→TSD`)
- **単発 T-Spin・ドネイト**: 中盤 TST、STMB ケイブ、社畜トレイン、階段ドネイト (Kaidan)、クリーン井戸上ドネイト、掘りドネイト (Downstack Donation)、浮き TSD、フィンスピン / Polymer TSD、屋根付き TSD
- **持続積み・土台**: LST 積み、ST 積み、6-3 積み、9-0 端開け積み、チェッカーボードパリティ評価、TST/STSD/DT/C-Spin/STMB 屋根待ち土台認識、攻撃が発生しない非 T ミニスピンと過剰ソフトドロップの抑制

---

## 3. 実行コマンド

```sh
# 解説付きデモ（開幕→TST→8ラインPC→DPC→6ラインPC ループを確認）
cargo run --release -p intetrigence-arena --bin arena -- human-demo --seed 30001 --turns 45 --preview 13

# 実戦視界（NEXT 5）＋ゴミ投入下での中盤テンプレ・ドネイト確認
cargo run --release -p intetrigence-arena --bin arena -- human-demo --seed 30001 --turns 60 --preview 5 --garbage-every 10 --garbage-rows 2 --board

# Rust レフェリー経由での対戦・リプレイ検証・動画生成
cargo run --release -p intetrigence-arena --bin arena -- match --bot human --no-attax --seeds 30001 --sheets A --turns 60 --out out/human-smoke
cargo run --release -p intetrigence-arena --bin arena -- verify out/human-smoke
cargo run --release -p intetrigence-arena --bin arena -- render --replay out/human-smoke/replays/seed-30001-sheet-A.jsonl --out out/human-smoke/seed-30001-A.mp4

# s2-bot-lab ブリッジ（Attax 等との対戦で人間参考モードを使用）
S2LAB_HUMAN_STYLE=1 bun adapters/s2lab/run-match.mjs --games 1 --seed 9001 --max-locks 60 --out out/human-lab-smoke.jsonl
```

---

## 4. 実測デモ・検証結果

- **開幕 1 巡目カバー率（7! 全数検証）**: はちみつ砲＋伯父蜜砲＋迷走砲（左右反転込み）で **5,040 / 5,040（100.00%）**。実戦準拠の NEXT 5（+ 袋残り 1 ミノ推論）でも **5,040 / 5,040（100.00%）**。
- **開幕 → 8 ライン PC → 7 種 DPC → 6 ライン PC ループ実測（12 シード分散検証）**:
  - 例 `seed=30001`: はちみつ砲 1巡目→2巡目理想A (`Full TST`) → TSD 付き 5 ライン PC（8L PC）→ O残し TSD-DPC (`Full TSD`) → TSD 付き 4 ライン PC（6L PC）→ 36 手目から 2 周目はちみつ砲へ自動ループ（42 手中 TST 1 / TSD 3 / PC 2）。
  - 例 `seed=400009`: 迷走砲 1巡目→2巡目理想 `J>O` (`Full TST`) → TSD 付き 5 ライン PC（8L PC）→ Z残し くるま DPC (`Full TSD`) → Quad 付き 4 ライン PC（6L PC）→ 36 手目から 2 周目はちみつ砲へ自動ループ（42 手中 TST 1 / TSD 2 / Quad 1 / PC 2）。
- **実戦 NEXT 5 ＋ 10 手ごとゴミ 2 行投入下の中盤デモ（`seed=30001`, 60 手）**:
  - ゴミ挿入時に自動で開幕をキャンセルし、中盤 TD/C-Spin の TST 回収 → 掘りドネイト TSD 連発 → テトリス (Quad) → STMB ケイブ TSD → B2B Surge 解放まで一連で実行（Attack 60 = **1.00 atk/piece**、TST 1 / TSD 5 / Quad 2）。

## 5. 最新 Attax との対戦成績

2026-11-28 JST に、Attax の `main` [`4be70e9`](https://github.com/souta-lab/attax/commit/4be70e935c8ffd9bb5b5193fccec1ca766eac72e) と S2 Lab の配置対戦を実施した。Attax は常駐 GPU 版 `pfserve`、S2 config O、幅96。自機は `intetrigence-human`、決定論的探索の深さ12・幅96・8スレッド、ゴミの穴予測は SplitBurst。両者の公開キューは現在ミノ込み14個、論理クロックは1 PPS。各シリーズでは調整に使っていない連続100シードを開始前に登録し、左右の席を交互にした。

| 自機の調整 | シード | 勝 | 敗 | 中断 | 勝率 |
| --- | --- | ---: | ---: | ---: | ---: |
| 探索候補の多様化 | 962001–962100 | 48 | 44 | 8 | 48% |
| 探索候補の多様化と非 T ミニスピンの調整 | 963001–963100 | 51 | 35 | 14 | **51%** |

両シリーズの中断はすべて、Attax がトップアウト前にレフェリーが採用可能な手を返せなかった局。勝率は勝利数を予定局数100で割った。再評価では左席21勝18敗・11中断、右席30勝17敗・3中断だった。

両シリーズの全200局で記録済みの着手をレフェリーに再適用し、勝敗と中断件数の一致を確認した。

[再評価の集計](../out/human-attax-4be70e9/evaluation-963001-summary.json) · [再評価の対局ログ](../out/human-attax-4be70e9/evaluation-963001.jsonl) · [再評価の再検証ログ](../out/human-attax-4be70e9/evaluation-963001-verification.log) · [初回評価の集計](../out/human-attax-4be70e9/evaluation-962001-summary.json)
