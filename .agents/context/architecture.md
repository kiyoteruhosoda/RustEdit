# Architecture Context (DDD + Polymorphism)

## レイヤ責務

- `src/domain/`: ドメインモデル、DSL の語彙/構文/意味評価の中核。
- `src/application.rs`: ユースケース調停、UI 要求とドメイン処理の接続。
- `src/infra/`: Reader/Decoder/Search/Cache/Export など外部境界。
- `src/ui/`, `src/render/`: プレゼンテーションと描画。

## 依存方向

- `ui/render -> application -> domain`
- `infra -> domain`（必要に応じ application ポート実装）
- `domain` は `ui` と `infra` を参照しない。

## ポリモーフィズム方針

- 閉じた選択肢: `enum`（検索モード、表示モードなど）。
- 拡張前提: `trait`（Reader/Cache/Exporter 戦略）。
- `dyn Trait` 導入時は以下をPR明記:
  - 所有権とライフタイム
  - `Send` / `Sync` 必要性
  - 静的ディスパッチとの差分理由

## GUI の配置

- ルートのパッケージ（`rust_log_view`）は `domain` / `application` / `infra` / `render` のライブラリだけで、GUI に依存しない
- 画面は `crates/plugin-log`（`ui/`・`app.rs`）、起動は `crates/rustedit`、土台は `crates/desk-shell`
