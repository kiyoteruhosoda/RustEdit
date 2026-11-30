# AGENTS.md

このリポジトリのエージェント運用は、以下の標準構成で管理する。

- `.agents/instructions/` : 実行ルール・禁止事項・品質ゲート
- `.agents/context/` : ドメイン/DSL/UI 仕様コンテキスト
- `.agents/skills/` : 反復作業の再利用手順（スキル）

## 適用範囲

- 本ファイルの適用範囲はリポジトリルート配下全体。
- 詳細規約は `.agents/` 以下の各ファイルを参照する。
- 指示優先順位は `system > developer > user > AGENTS.md > .agents/*`。

## 参照エントリポイント

1. `.agents/instructions/core.md`
2. `.agents/context/architecture.md`
3. `.agents/context/dsl.md`
4. `.agents/context/ui_state.md`
5. `.agents/skills/workflow.md`
