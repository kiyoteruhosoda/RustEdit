# DSL Context

## 現行モデル

- パイプライン: `where ... | context ... | select ... | limit ...`
- 既定フィールド: `lineNo`, `offset`, `byteLength`, `raw`
- スキーマ適用時は列名を型付き参照可能。

## 変更時の同時更新先

1. `src/domain/query/lexer.rs`
2. `src/domain/query/parser.rs`
3. `src/domain/query/ast.rs`
4. `src/domain/query/evaluator.rs`
5. `tests/test_dsl.rs`（必要に応じ他テスト）
6. `README.md` の DSL セクション

## 互換性ルール

- 既存クエリを破壊する変更は「破壊的変更」として扱う。
- 破壊的変更は PR に移行ガイド（旧→新の書き換え例）を必須記載。
