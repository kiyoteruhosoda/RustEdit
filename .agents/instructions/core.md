# Core Instructions (RustLogView)

## 1. ミッション

- 大容量ログ閲覧アプリとして、**ドメイン整合性**と**UI応答性**を同時に維持する。
- DDD 境界を守り、ポリモーフィズムで拡張容易性を維持する。

## 2. Rust 実装ルール

- `unwrap()` / `expect()` はテストコード以外で禁止。
- 失敗は `Result<T, E>` で返し、境界でエラー文脈を付与する。
- 公開範囲は `pub(crate)` 優先、`pub` は必要最小限。
- `panic!` は不変条件違反の最終防衛線に限定する。

## 3. 品質ゲート

マージ前に以下を順次実行する。

```bash
cargo fmt --all
cargo clippy --all-targets --all-features -- -D warnings
cargo build --workspace --all-features
cargo test --workspace --all-features
```

## 4. 禁止事項

- レイヤ違反依存（例: `ui` から `infra` 具体実装へ直結）。
- 計測なし `unsafe` 導入。
- DSL / UI 挙動変更を docs・tests 未反映でマージ。
- 無関係な大規模差分を同一 PR に混在。

## 5. PR 記載ルール

- Why（目的）→ What（変更）→ Impact（影響レイヤ）→ Verify（検証）→ Follow-up の順で記載。
- 影響レイヤは `domain/application/infra/ui` のいずれかで分類する。


## 6. UI コマンド規約

- `.agents/instructions/ui_command_policy.md` を参照し、UI からの操作は Command Bus 経由に統一する。
