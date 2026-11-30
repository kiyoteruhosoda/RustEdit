# RowProjection / VisualToken 設計メモ

## Why

LogView / TableView / BinaryView が個別実装で行可視化を持つと、
将来のハイライト仕様（検索一致・不可視文字・選択状態）の整合性が崩れやすい。
そのため **RowHandle を唯一の同一性** とし、DDD の Application/UI 境界で
投影戦略をポリモーフィックに切り替える土台を定義する。

## モデル

- `RowHandle` : ファイル内行の同一性（`file_id`, `line_no`, `offset`, `version`）。
- `RowProjection` : `RowHandle` をキーにした表示前の投影モデル。
- `VisualToken` : UI 表示に必要な最小単位（`span`, `token_kind`, `style_layer`）。

## 戦略

- `RowProjectionPort`（domain port）で `RowHandle -> RowProjection` を抽象化。
- `ProjectionStrategy`（ui）を共通基底にして、以下を分割。
  - `LogProjectionStrategy`
  - `TableProjectionStrategy`
  - `BinaryProjectionStrategy`
- UI は「どの Strategy を使うか」だけを責務とし、
  Token 構築ロジックを直接持たない。

## ハイライトのレイヤ設計

`HighlightRuleSet` は `HighlightRule` の集合を保持し、`style_layer` 順に合成する。

推奨レイヤ（小さい順に先適用）:

1. Base
2. Search
3. HiddenChar
4. Selection

これにより「検索一致の上から選択を重ねる」などの挙動を
View 非依存で再現できる。

## 3ビュー同一行の検証観点

`row handle` 単位で以下をテスト可能にする:

1. 同一 `RowHandle` から得られる `RowProjection` が不変である。
2. Log/Table/Binary が同じ `RowHandle` を入力に受け取る。
3. 3ビューの `VisualToken` 差分は Strategy 差に限定され、
   行同一性差分（別行参照）が発生しない。

検証アプローチ例:

- Application 層で `RowProjectionPort` をモックし、固定 `RowHandle` から固定 `RowProjection` を返す。
- 各 View Strategy に同じ `RowProjection.raw` と `HighlightRuleSet` を渡し、
  返却 Token の `span` が行境界を逸脱しないことを確認する。
- 選択行ジャンプ（Search -> Log, Table -> Log）で `RowHandle.line_no` 一致をアサートする。

## DDD 境界の意図

- Domain: `RowHandle`, `RowProjection`, `RowProjectionPort`
- UI/Presentation: `VisualToken`, `HighlightRuleSet`, `*ProjectionStrategy`

これにより domain は純粋な同一性と投影責務を維持し、
UI は表示戦略の差分だけを管理する。
