# バックログ

RustLogView 本体と edicore 描画エンジンの未実装・未修正項目の一覧。

- 完了した項目はこのファイルから削除する（経緯は git 履歴と PR を参照）。
- ID の由来: `R-n` = 機能ロードマップ、`N-n` = システムレビューでの指摘番号、`E-n` = edicore 仕様書ベースのバックログ番号。

## 優先度の定義

| 優先度 | 意味 |
|---|---|
| P0 | 次のマイルストーンの前提。これが無いと先へ進めない |
| P1 | 製品として必須。ユーザー影響が大きい機能・不具合 |
| P2 | 正確性・品質・利便性の改善。順次対応 |
| P3 | あれば良い。意味論の整備・拡張機能 |

---

## 1. 一覧

### 1.1 RustLogView 本体

残件なし。

直近で完了した項目（詳細は git 履歴と各ドキュメント）:

| ID | やること | 決定・成果物 |
|---|---|---|
| N-24 | DSL ステージ順の意味論 | 記述順どおりに評価する意味論へ置換。`docs/ログビューア DSL 仕様書案.md` §19.2 |
| N-25 | 日時リテラルのタイムゾーン方針 | 裸のリテラルは比較相手（ログ側）のオフセットで解釈。同 §14.4.1 |
| N-26 | DSL emit の二重 read+decode 解消 | 1 行 1 回の read+decode に統合。`src/infra/dsl_engine.rs` |
| R-8 | ビューア機能の拡充 | ブックマーク／複数パターン色分け／検索履歴／単語・除外検索／フォント・テーマ・折返し幅／`.rlvp` 読み込み |

### 1.2 RustEdit と統合

ログ閲覧と編集を、共通の土台 (`desk-shell`) の上のプラグインとして 1 つのアプリにする。段階と残りは `docs/rustedit_ja.md` の「統合の段階」。

### 1.3 edicore 描画エンジン

P1 / P2 の残件なし。

---

## 2. edicore 描画エンジン

根拠仕様書: 「テキストエディタ描画エンジン 設計仕様書 v0.1 (Draft)」(Direct2D 1.1 + DirectWrite / Win32 / Rust)。
§13 未決事項の決定は `docs/edicore_spec_decisions_ja.md` に記録済み（E-15 完了）。

クレート構成:

| クレート | 層 | 備考 |
|---|---|---|
| `edicore-text` | Document | Rope・編集・Undo |
| `edicore-layout` | Layout | 文字幅・折返し・折畳み・`LayoutSnapshot` |
| `edicore-render` | Render | `RenderTarget`・レイヤ合成・装飾 |
| `edicore-view` | View | キャレット・編集・選択・IME 状態 |
| `edicore-syntax` | — | 非同期ハイライトワーカー |
| `edicore-d2d` | バックエンド | Windows 専用 |
| `edicore-win32` | シェル | Windows 専用 |

CI は 2 ジョブ構成（`.github/workflows/ci.yml`）。`quality-gate`
(ubuntu-latest) がフォーマット・lint・依存境界・単体テストと描画命令列の
ゴールデン比較を回し、`windows` (windows-latest) が Windows 専用クレートを
ビルドして実機スモークテスト (窓を開き、D2D デバイスを作り、
`WM_MOUSEWHEEL` / `WM_IME_*` を合成する) を回す。それでもなお実機の目視が
要る項目は `docs/edicore_windows_verification_ja.md` のチェックリストで
管理する。

折畳み範囲（`FoldRange`）を決めるのは呼び出し側（構文情報を持つ層）で、
`LayoutEngine` は与えられた範囲の表示行を隠すことだけを担う。構文からの
折畳み範囲抽出は edicore-syntax 側の将来課題。
