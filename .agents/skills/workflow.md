# Workflow Skill

## 目的

RustLogView での変更を、DDD境界を崩さず再現可能に進める。

## 手順

1. 変更対象を `domain/application/infra/ui` のいずれかへ分類。
2. 依存方向違反がないかを先に確認。
3. 必要なら `enum`/`trait` で振る舞いを抽象化。
4. DSL/UI 変更なら `.agents/context/*.md` の同時更新対象を確認。
5. 品質ゲート（fmt/clippy/build/test）を実行。
6. PR に Why/Impact/Verify/Follow-up を記載。

## 失敗時リカバリ

- `clippy -D warnings` 失敗時は警告を抑制せず根本修正する。
- テスト失敗時は「再現コマンド」「原因仮説」「修正方針」をPRに残す。
