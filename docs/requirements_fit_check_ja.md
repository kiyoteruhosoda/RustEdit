# Rust製ログビューア 要件適合チェック（2026-04-28 更新）

## 判定サマリ

- **MVP（16章）**: 8項目中 **8/8 対応**（NoWrap運用前提）。
- **全体（1〜16章）**:
  - **対応**: 大容量読込/検索/前後行抽出、複数エンコード、抽出編集、ローカルSQLiteキャッシュ、検索キャンセル、外部DB非依存、文字選択（ドラッグ/ダブルクリック）。
  - **部分対応**: スキーマ有りログ（独自スキーマ定義の適用）、CSV/TSV/JSONL入力の専用パース、Wrapped表示時の超大容量性能保証。
  - **未対応**: 独自プロジェクト形式保存、型付きスキーマ（integer/decimal/datetime/boolean）の厳密評価。

## 直近の反映事項（UI/運用）

- `LineDisplayMode`（`NoWrap` / `Wrapped`）を導入。
- **NoWrap**: 仮想スクロール + 水平スクロールで大容量向け表示。
- **Wrapped**: 1論理行を複数表示行として扱う表示（可読性重視）。
- 長行対策: 省略表示 + インライン展開 + Detail Window。
- Debug Window: メイン内表示 / 別viewport（detached）を切替可能。
- 選択行の byte-level 診断: line offset / byte_len / hex preview を表示。
- 行テキスト選択: ドラッグ選択 + ダブルクリック単語選択（記号・空白区切り）。

## 要件別チェック

| 章 | 要件 | 判定 | 根拠 |
|---|---|---|---|
| 1 | 目的（安全/高速な閲覧・検索・抽出・保存・編集） | 対応 | `LogFile` 集約で open/read/search/extract/query を提供し、抽出編集・保存まで完結。 |
| 2 | Windows + Rust + ローカル完結 | 対応 | Rust実装。ローカルSQLite/ローカルファイルのみ利用。 |
| 3 | 入力形式（text/CSV/TSV/JSONL/独自/不定形/バイナリ混在） | 部分対応 | 行単位処理は強いが、CSV/TSV/JSONL入力の専用デコーダ戦略は未導入。 |
| 3 | エンコード自動判定 + 明示指定 | 対応 | BOM + chardetng 自動判定、UI指定可。 |
| 4 | チャンク読込/遅延読込/1GBで固まらない | 部分対応 | NoWrap は仮想スクロールで対応。Wrapped は可読性優先実装で巨大ファイル時は注意。 |
| 4 | NUL/不正バイト継続処理 | 対応 | lossy decode + 可視化で処理継続。 |
| 5 | 行表示（行番号/オフセット/ジャンプ/仮想スクロール/可視化） | 対応 | 行番号/ジャンプ/可視化に加え、行選択とバイト診断を追加。 |
| 5 | 文字選択（ダブルクリック単語選択） | 対応 | selectable label によりドラッグ/ダブルクリック選択をサポート。 |
| 6 | スキーマ定義（型付き） | 部分対応 | 仮想固定列中心で、ユーザー定義スキーマ/型システムは未実装。 |
| 6 | スキーマなし検索（全文/regex/行範囲/オフセット範囲） | 対応 | Contains/Regex/line_range/offset_range 実装済み。 |
| 7 | SQL風演算子（=,!=,>,>=,<,<=,LIKE,regex,AND/OR/NOT,括弧） | 対応 | query_engine で対応。 |
| 7 | 日時範囲/数値範囲 | 部分対応 | 数値比較は可。日時型の厳密評価は未実装。 |
| 8 | 前後行表示（重複マージ/ハイライト/保存反映） | 対応 | ContextExtractor により重複結合/一致行保持。 |
| 9 | 抽出結果管理（一覧/行番号/オフセット/保存/編集/別保存） | 対応 | 抽出結果の編集・削除・別名保存を提供。 |
| 9 | 保存形式（text/csv/tsv/jsonl/独自プロジェクト） | 部分対応 | text/csv/tsv/jsonl は対応、独自プロジェクト形式は未実装。 |
| 10 | 元ファイル非破壊・抽出結果中心編集 | 対応 | 抽出結果編集 + 別ファイル保存。 |
| 11 | インデックスキャッシュ（メタ/行オフセット等） | 対応 | path/size/mtime/hash/encoding/line_ending/entries を保持。 |
| 12 | 外部DB禁止、ローカルのみ | 対応 | 外部DB未使用、ローカルSQLiteのみ。 |
| 13 | 性能要件（非ブロッキング/遅延/再オープン高速/キャンセル） | 部分対応 | NoWrap運用で要件を満たしやすい。Wrappedの大容量性能は追加最適化余地あり。 |
| 14 | エラー耐性（不正データ継続/巨大行/壊れスキーマ/キャッシュ再生成） | 部分対応 | 不正データ・巨大行・キャッシュ再生成は対応。壊れたユーザー定義スキーマ評価は未対応。 |
| 15 | 非機能（UI差し替え可能、Core/UI分離） | 対応 | domain/infra/render/ui を分離。 |
| 16 | MVP 8項目 | 対応 | 初期MVPは満たす。 |

## DDD + ポリモーフィズム観点の次アクション

1. **Schema境界づけコンテキストの追加**
   - `LogSchema` 集約 + `FieldType` 値オブジェクト。
   - `SchemaRepository` を導入し、ファイル毎スキーマ設定を永続化。

2. **入力デコードの戦略化（Polymorphism）**
   - `RowDecoder` trait を中核に `RawDecoder` / `DelimitedDecoder` / `JsonlDecoder` を差し替え。
   - UIは `DecoderPolicy` を選ぶだけにし、ドメインサービスで解決。

3. **表示戦略の最適化**
   - `LineRenderStrategy`（VirtualizedNoWrap / VirtualizedWrapped）を導入し、Wrappedでも可変行高の仮想化を実現。

4. **Query型システム強化**
   - `TypedValue`（String/Integer/Decimal/DateTime/Boolean）を導入し、比較演算子を型安全化。

5. **Exporter拡張**
   - `Exporter` trait に `ProjectExporter` を追加し、独自プロジェクト形式を実装。

## 結論

- 現状は **MVPの実運用要件を満たす** ところまで到達。
- 次フェーズは **Schema/Decoder/Render のポリモーフィック設計** を強化し、
  「型付き解析」と「Wrapped大容量性能」を詰めるのが最短です。

## 要件→ユースケース→モジュール 対応表（DDD Context 明文化）

| 要件 | ユースケース | Bounded Context / モジュール |
|---|---|---|
| DSLで条件抽出し、列選択まで一貫して実行したい | `ExecuteDslCommand` による DSL 実行 | **Query Context**: `src/domain/query/*`（語彙/構文/意味）、`src/infra/dsl_engine.rs`（実行）、`src/application/dsl_command.rs`（調停） |
| UIから全文/正規表現検索をキャンセル可能で実行したい | 検索開始・進捗反映・キャンセル | **Application境界経由の Search**: `src/application/command_bus.rs`、`src/infra/search_engine.rs`（`SearchStrategy`） |
| 文字化け耐性を保ちつつ再オープン（再デコード）したい | エンコード変更再オープン | **Encoding Context**: `src/infra/encoding.rs`（`EncodingPort`）、`src/application/reopen_with_encoding_command.rs` |
| バイト列→表示スパン変換をUI実装から分離したい | 行描画戦略を差し替える | **Presentation Context**: `src/render/*`（`LineRenderStrategy` / `ByteRenderer`） |
| デコーダ実装差し替えで DSL/検索結果を維持したい | Raw/Delimited/JSONL デコード差し替え | **Encoding + Query連携**: `src/infra/decoder.rs`（`RowDecoder`）、`src/domain/query/*` |
| UI変更が検索/DSL/再エンコード仕様へ波及しないことを担保したい | ユースケース契約テスト | `tests/test_usecase_contracts.rs`（DSL実行・検索・再エンコードの契約） |
