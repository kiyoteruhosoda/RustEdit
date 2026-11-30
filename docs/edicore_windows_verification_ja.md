# edicore — Windows 実機での検証手順

`edicore-d2d` / `edicore-win32` は Windows がないと動作を確認できない。
検証は 3 段階に分かれる。

| 段階 | 何を守るか | どこで走るか |
|---|---|---|
| 単体テスト | プラットフォーム非依存の判断 (キー翻訳表・ホイールの行換算・DPI 手順) | `quality-gate` (ubuntu-latest) |
| ゴールデン比較 | **描画命令列**の同一性 (桁グリッド・IME の節下線・制御文字記号) | `quality-gate` (ubuntu-latest) |
| スモークテスト | 実際に窓を開き、D2D デバイスを作り、メッセージを流す経路 | `windows` (windows-latest) |

CI の定義は `.github/workflows/ci.yml`。

ゴールデン比較 (`crates/edicore-render/tests/golden.rs`) は
`RecordingTarget` が記録した `DrawCommand` 列をテキストへ整形して固定する。
整数グリッド前提 (P3) で座標に曖昧さがないため、画面を撮らずに
「見た目が変わったか」を判定できる。更新は
`UPDATE_GOLDEN=1 cargo test -p edicore-render --test golden`。

スモークテスト (`crates/edicore-win32/tests/smoke.rs`) は `SendMessageW` で
`WM_MOUSEWHEEL` / `WM_IME_*` などを合成し、WndProc から `EditorView` までを
実際に通す。GitHub Actions のランナーには GPU も IME もないため、
D3D11 は WARP へ落ち、`ImmGetCompositionStringW` は何も返さない。
IMM32 の読み出しから先は `EditorWindowHandler::apply_composition` として
切り出してあり、テストはそこへ直接変換内容を渡す。

以下は**なお実機でのみ確認できる項目**のチェックリスト。実施したら結果を
この文書に追記する。CI が押さえた項目は `[x]` にして根拠のテスト名を添える。

---

## E-1: `edicore-d2d` (Direct2D / DirectWrite)

- [x] レンダラが等幅グリッドどおりの advance を発行する
  - `golden.rs::glyph_runs_sit_on_the_column_grid` — 全角・半角・タブ・絵文字・
    結合文字・EAA・全角空白を混ぜた行で、原点が桁/行グリッド上にあり
    advance が `char_columns(ch) × char_width` ちょうどであることを表明する
  - `golden.rs::runs_advance_left_to_right_without_overlap` /
    `horizontal_scroll_keeps_the_column_grid` — ラン同士が重ならず、
    横スクロールでも桁グリッドから外れない
  - `golden.rs::golden_mixed_width_text` — 命令列の全文を固定
- [ ] 実フォントでも桁位置が桁ガイド線と一致する
  - `Consolas` / `MS ゴシック` / `Yu Gothic UI` の 3 種で確認する。
    上の自動化はレンダラが出す advance までしか見ない。それを
    `DrawGlyphRun` がそのまま使っているか (フォント固有の advance や
    カーニングが混ざらないか) は実機でしか見えない
- [ ] フォールバックフォントの文字も桁が崩れない
  - 絵文字 (🎉)、稀少漢字 (𠮷)、記号 (①②③) を含む行で桁ずれがない
- [ ] プロポーショナルフォント (`Meiryo` など) を選んでも桁が破綻しない
  - 決定 #3 のとおり advance が強制される (字間は不自然になってよい)
- [ ] `FontMetrics` が `'0'` の advance から算出されている
  - フォント変更で `char_width` が変わり、桁ガイドが追従する
- [ ] レンダリングパラメータが固定されている
  - Windows の ClearType 設定を変えても見た目が変わらない
- [ ] ハードウェアデバイス生成失敗時に WARP へフォールバックする
  - リモートデスクトップ接続で起動できる
- [ ] デバイスロストから復帰する
  - `dxcap` / ドライバ更新 / TDR (`TdrDelay` を短くして GPU ハング) 後、
    再描画が復帰する。**再レイアウトは走らない** (行数の多い文書で
    復帰が一瞬であることを確認)

## E-2: `edicore-win32` (WndProc / スクロール)

- [x] ウィンドウが開き、1 フレームが提示される
  - `smoke.rs::window_opens_and_dispatches_messages` /
    `one_frame_renders_and_presents`
- [x] ホイールが `SPI_GETWHEELSCROLLLINES` の設定行数どおりにスクロールする
  - `smoke.rs::mouse_wheel_scrolls_the_configured_number_of_lines` —
    `WM_MOUSEWHEEL` を合成し、期待値をテスト側でも同じ SPI 設定から算出する
    (ランナーの設定を決め打ちしない)。`WHEEL_PAGESCROLL` と
    「スクロールしない」設定 (0) の分岐も含む
- [x] 高精度ホイール (Precision Touchpad) で行スナップが崩れない
  - 上と同じテスト — 1/4 ノッチ × 4 が 1 ノッチと同量になることを確認する。
    端数が捨てられていると合計が足りなくなる
- [ ] 実機のホイール設定変更が即座に反映される
  - コントロールパネルで 1 行 / 3 行 / 「一度に 1 画面」を切り替えながら操作する。
    自動化は 1 回の起動中の値しか見ない
- [ ] スクロールバーの各操作 (矢印 / ページ / つまみドラッグ) が効く
- [ ] 垂直スクロールが `Present1` のシフトで行われている
  - GPU プロファイラで、スクロール 1 行あたりの描画が
    「露出した 1 行ぶん」で済んでいる

## E-4: IME

- [x] 変換中文字列が `Document` に入らない
  - `smoke.rs::ime_messages_drive_the_clause_underline_source` —
    変換中は `Document::version()` が動かないことを確認する
    (変換中の `WM_CHAR` を握り潰す経路も含む)
- [x] 節ごとに下線の種別が変わる
  - `golden.rs::ime_clause_underlines_are_drawn_per_clause` —
    変換済み = 実線 1 本 / 注目節 = 実線 2 本 (二重線) を、実際に発行される
    `draw_line` の本数と座標で判定する
  - `golden.rs::ime_unconverted_clause_uses_a_dotted_underline` — 未変換 = 点線
  - `golden.rs::golden_ime_composition` — 背景・下線・変換中キャレットを含む
    命令列の全文を固定
  - `smoke.rs::ime_messages_drive_the_clause_underline_source` —
    `WM_IME_STARTCOMPOSITION` → 変換更新 → `WM_IME_ENDCOMPOSITION` で
    節下線の装飾ソースが正しく着き・消えることを確認する
- [ ] 変換中文字列がキャレット位置にオーバーレイ表示される
  - 現状は節下線 (`ImeSource::underlines`) だけを `EditorWindowHandler` へ
    結線してある。**変換中文字列そのもののグリフ**はシェル層が
    `ImeSource::composition_run` を使って描く必要があり、未実装。
    背景 (`ImeSource::backgrounds`) はグリフと同時でないと本文を塗り潰した
    空白の帯になるため、意図的に一緒に保留している。実機では下線だけが出る
- [ ] 確定でドキュメントに反映される
- [ ] 候補ウィンドウがキャレットに追従する
  - キャレットを動かさずに変換候補を切り替えても候補窓がちらつかない
- [ ] 絵文字を含む変換 (IME の絵文字パレット) で節の下線がずれない
  - UTF-16 → UTF-8 の対応付けの検証

## E-7: DPI とデバイスロスト

- [ ] DPI の異なるモニタ間を移動しても表示が崩れない
  - 100% と 200% のモニタ間でウィンドウをドラッグ
  - 移動直後の 1 フレームで桁がずれない (手順の順序の検証)
- [ ] DPI 変更後も桁ガイド・ルーラ・行番号が整合する
- [ ] `WM_DPICHANGED` の推奨矩形が尊重される
  - ウィンドウの物理サイズが見かけ上変わらない

## E-13: アクセシビリティ

- [ ] スクリーンリーダー (ナレーター / NVDA) がキャレット位置を取得できる
- [ ] 選択範囲の変更が読み上げられる
- [ ] 文書の変更が通知される

---

## 実施記録

| 日付 | 環境 | 実施項目 | 結果 |
|---|---|---|---|
| (未実施) | | | |
