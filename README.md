# RustLogView

500 MB〜1 GB 超の大容量ログファイルを高速・安全に閲覧・検索・抽出できる Windows 向け GUI ログビューア。Rust + egui/eframe 製。

ログ閲覧はテキストエディタ **RustEdit** に統合された（実行ファイルは `rustedit.exe`）。`.log` と大きなファイルは下記のログビューアで、それ以外はエディタで開く。作りは [docs/rustedit_ja.md](docs/rustedit_ja.md) にある。

---

## 特徴

| 機能 | 詳細 |
|---|---|
| 大容量対応 | 行インデックス + 位置指定読み出し。ファイル全体をメモリに読み込まない。開いたままログのローテーション/削除ができる |
| 仮想スクロール | 表示行のみ描画。億行クラスでも UI はフリーズしない |
| リロード / 追従 | F5 で再読込。Follow tail で追記分だけを増分インデックスして自動追従（上へスクロールすると一時停止） |
| 多エンコード | UTF-8 / UTF-8 BOM / UTF-16 LE / UTF-16 BE / Shift_JIS (CP932) / EUC-JP を自動判別 |
| バイナリ混在 | NUL・不正バイト・制御文字を可視化。クラッシュなし |
| 高速検索 | aho-corasick (Contains) / regex / 行範囲 / DSL の 4 モード。単語単位一致 (Whole word) と除外検索 (NOT) を切替可能 |
| 検索履歴 | 実行した検索をオプションごと記憶し、ドロップダウンから再実行 |
| ブックマーク | 行をマークして一覧・前後ジャンプ (Ctrl+B / F2 / Shift+F2)。行番号の左端クリックでも付けられる。プロジェクトファイルに保存 |
| 色分けハイライト | 検索とは独立した常設ハイライトを複数登録。8 色パレットから選択し、Log View / Search 結果の両方に適用 |
| 表示のカスタマイズ | Settings (Ctrl+,) でフォントサイズ・テーマ (System / Dark / Light)・折り返し幅 (桁数指定) を設定し、次回起動でも復元 |
| 検索と絞り込み | Ctrl+F で検索欄へ移動し、Enter でファイル全体を検索。Narrow results で今の結果の中をさらに絞り込む (in-memory)。Undo / Clear で履歴管理 |
| 前後行コンテキスト | Before/After を指定して検索 → マッチ行を黄色、文脈行を淡色で表示 |
| 多形式エクスポート | Plain Text / CSV / TSV / JSON Lines / Project (.rlvp)。出力エンコードは UTF-8 / UTF-8 BOM / CP932 から選択 |
| プロジェクトファイル | 調査状態（対象ログ・ブックマーク・ハイライト・検索履歴）を `.rlvp` に保存し、読み込みで復元 |
| 複数ファイル / タブ | 複数ファイルをタブで同時オープン。ダイアログの複数選択・ファイルドロップに対応 |
| 設定の永続化 | ウィンドウサイズ・表示トグル・既定エンコード・エクスポート既定・最近使ったファイルを保存。タブ構成の復元も選択可 |
| スキーマ × 表表示 | スキーマを適用すると Excel ライクな列表示。GUI スキーマエディタ、CSV / TSV プリセット、クォート付き CSV に対応 |
| Table の絞り込み連動 | 全行 / 検索結果のみ / DSL 結果のみを切り替えて表示 |
| DSL クエリ | `where … | context … | select … | sort … | limit … | export …` のパイプライン式 DSL。補完候補と行・列つきエラー表示つき（`highlight` はUIハイライト責務） |
| SQLite キャッシュ | 行インデックスをローカル DB にキャッシュ。2 回目以降の起動が即時 |
| デバッグウィンドウ | OS ネイティブの別ウィンドウで表示。ファイル状態・検索状態・メモリ・ログ |

---

## 画面構成

```
┌─────────────────────────────────────────────────────────────┐
│ File View Help                                              │
├─────────────────────────────────────────────────────────────┤
│ a.log ✕  b.log ✕  c.log ▓▓░ 47%  +                          │
├─────────────────────────────────────────────────────────────┤
│ Log  Results 1,204  Table │ ← → Go to line… │ Reload Follow │
├───────────────────────────────────────┬──┬──────────────────┤
│◆    1  2026-… INFO  Started           │  │ Text Regex Lines DSL
│▌    2  2026-… ERROR Timeout           │▓ │ [ERROR          ]│
│     3  2026-… WARN  Retrying          │█ │ Aa Word NOT      │
│     …                                 │▓ │ [Search] [Narrow]│
│                                       │  │ 1,204 matches …  │
│                                       │  │ ‹ Previous Next ›│
│                                       │全│ ▸ Highlights     │
│                                       │体│ ▸ Bookmarks      │
│                                       │図│ ▸ Export         │
├───────────────────────────────────────┴──┴──────────────────┤
│ UTF-8 │ CRLF │ 3.6 MiB            Line 2 of 8,432,101 │ Match 1 of 1,204 │
└─────────────────────────────────────────────────────────────┘
```

- **全体図**: ログの右端の細い帯がファイル全体を表す。ヒットの濃さ・ブックマーク・いま見ている範囲が見え、クリックやドラッグでその位置へ移動できる
- **テーマ**: Dark（青写真の青）と Light（連続帳票の緑の縞）。View ▸ Theme、Settings（Ctrl+,）、コマンドパレットのどれからでも切り替えられる
- **スキーマ**: 操作は Table ビューの上部にある
- **フォント**: Iosevka を同梱。ログ本文は等幅（Term 版）で、日本語が半角 2 文字ぶんの幅に揃う

---

## 使い方

### ファイルを開く

- メニュー **File ▸ Open…** または上部の **Open File…** ボタン
- ウィンドウへのドラッグ＆ドロップ
- 複数ファイルはタブで切り替え。各タブはサーチ・スキーマ・スクロール位置を独立して保持
- タブ右の **✕** で閉じる

### Log View

- 行番号列は左に固定。コンテンツを横スクロールしても行番号は常に左端に残る
- 行番号をクリックすると行が選択状態になり、黄色の枠で囲まれる（テキスト選択色とは別色）
- ダブルクリック選択 / ドラッグ選択 / `Ctrl + C` でテキストコピー
- 行を右クリック → コンテキストメニュー
  - **Open Detail** … 改行・折り返し対応の詳細ウィンドウで全文表示
  - **Copy** … 行内容をクリップボードへ
- View メニューの **Show ↵ / Show ␣→ / Show \xXX** で空白・制御文字の可視化トグル
- **Line Display: Wrapped / NoWrap** で長行の折り返し切替
- 行頭の **◆** をクリック（または `Ctrl+B`）でブックマークをトグル。`F2` / `Shift+F2` で前後のブックマークへジャンプ
- View メニューで **Font size** / **Theme** / **Wrap at N cols** を変更（`Wrap at 0` はパネル幅で折り返し）

### Search

右側 **Search** パネルから実行。

| モード | 説明 |
|---|---|
| Contains | aho-corasick による高速部分一致 |
| Regex | `regex` クレートによる正規表現 |
| Line Range | 指定行番号範囲を全件返す |
| DSL | パイプライン式 DSL（後述） |

- **Case sensitive / Whole word / NOT** で一致条件を調整。`Whole word` は単語境界 (`\b`) でのみ一致し、`NOT` は一致しない行を選ぶ
- **History** ドロップダウンから過去の検索をオプションごと再実行（`Clear history` で消去）
- **Highlights** セクションで常設の色分けハイライトを追加・編集。検索とは独立して残り、Log View と Search 結果の両方に適用される
- **Bookmarks** セクションでマークした行を一覧・ジャンプ・削除
- **Before / After** に N を入れて検索すると、マッチ行 ± N 行のコンテキストが結果に含まれる
- 検索結果がある状態で再度 Search すると **既存結果を in-memory で絞り込む**（再スキャンなし）。`Clear results` でリセット、`Undo filter` で 1 段階戻す
- 結果行クリックで Log View へジャンプ。右クリックで Open Detail / Copy
- **Save as: CSV / TSV / Plain Text / JSON Lines / Project** + **Save…** で結果ファイル保存。Before/After を設定していればコンテキスト付きで出力

### Table（スキーマ適用時のみ意味あり）

- Log View / Search の隣に **Table** タブ
- 1 行 = 1 ログ行、列 = スキーマで定義されたフィールド
- セル右クリックで Open Detail / Copy（元の生 1 行が対象）
- 列ヘッダーは `name: type` 形式で表示。型に応じて色分け
  - integer / decimal: 青系
  - boolean: 緑系
  - datetime: 橙系
  - null: 灰系
  - string: 既定色

### スキーマの適用

`Schema:` ストリップから操作。

| ボタン | 動作 |
|---|---|
| `Apply…` | JSON ファイルからスキーマを読み込み、検証して適用 |
| `CSV` | 先頭 8 行を `,` で分割し列数を推定 → `col0..colN-1`（全 string）の暫定スキーマを生成して適用 |
| `TSV` | `CSV` と同じだが区切り文字が `\t` |
| `Save` | 現在のスキーマを **ファイルパスごとに永続化**（再オープン時に自動再適用） |
| `Clear` | スキーマを解除し、永続化されたマッピングも削除 |

#### スキーマ JSON 形式

```json
{
  "name": "application_log",
  "format": "delimited",
  "encoding": "cp932",
  "delimiter": ",",
  "columns": [
    { "name": "timestamp", "type": "datetime" },
    { "name": "level",     "type": "string" },
    { "name": "message",   "type": "string" }
  ]
}
```

`format` は `"delimited"` / `"jsonl"` のどちらか。`columns[].type` は `string` / `integer` / `decimal` / `datetime` / `boolean`。

スキーマを適用すると DSL の `where level == "ERROR"` のような **型付き条件** が使えるようになる。

#### 永続化先

- Windows: `%APPDATA%\RustLogView\schemas\<hash>.schema.json`
- Linux:   `~/.local/share/RustLogView/schemas/<hash>.schema.json`

`<hash>` はファイルの絶対パスから生成される xxh3-64 ダイジェスト。

---

## 検索 DSL

Search パネルで **DSL** モードを選択すると複数ステージのパイプラインが書ける。スキーマ未適用時は `raw` のみ参照可能。

### 既定フィールド

| フィールド | 型 | 由来 |
|---|---|---|
| `lineNo` | integer | 1-based 行番号 |
| `offset` | integer | バイトオフセット |
| `byteLength` | integer | その行のバイト長 |
| `raw` | string | 改行を除いた行内容 |

スキーマ適用時はそれに加えて `columns[].name` を直接参照可能（例 `level`, `timestamp`）。

### ステージ

| ステージ | 役割 |
|---|---|
| `where <expr>` | 行を絞り込む |
| `context before N after M` | マッチ行 ± のコンテキスト窓を作成（重複窓はマージ） |
| `select col1, col2, …` | 出力列を選択 |
| `limit N` | 出力件数を制限 |


### highlight句の責務分担（重要）

- DSL仕様書には `highlight` 句の記述がありますが、**現行のDSL実装ステージは `where / context / select / limit` のみ**です。
- `highlight` はドメインクエリ実行（抽出・投影・件数制御）には含めず、**UIレイヤの検索結果ハイライト機能**として処理します。
- そのため `| highlight ...` をDSLに含めると、現行実装では構文エラー（未知ステージ）として拒否されます。

### サンプル

```dsl
where raw.contains("ERROR")
| context before 5 after 5
| select lineNo, raw
| limit 1000
```

```dsl
where level == "ERROR" && statusCode >= 500
| select timestamp, level, statusCode, message
| limit 200
```

### 文字列関数

`raw.contains("foo")`, `raw.startsWith("…")`, `raw.endsWith("…")`, `raw.regex("WARN|ERROR")`, `field.isEmpty()`, `field.isNotEmpty()`, `field.isNull()`, `field.isNotNull()`

---

## 制御文字 / 特殊文字の可視化

| 文字 | 表示 | 色 |
|---|---|---|
| LF `\n` | `↵` | 薄灰 |
| CRLF `\r\n` | `␍↵` | 薄灰 |
| TAB `\t` | `→` | 薄青 |
| NUL `\x00` | `\x00` | 赤 |
| その他制御文字 | `\xXX` | 橙 |
| U+FFFD | `\u{FFFD}` | 橙 |
| 全角スペース U+3000 | `␣` | 紫 |

リリースバンドルには DejaVu Sans Mono を内蔵している。さらに `assets/fonts/NotoSansJP-Regular.otf`（Google Noto Sans JP / OFL）を同梱すると、日本語 UI（ツールボックス・パネル・ログ）のグリフを優先して描画できる。

---

## デバッグウィンドウ

**View ▸ Debug Window** で **OS ネイティブの別ウィンドウ** として開く。メインウィンドウから独立して移動・リサイズ可能。OS のウィンドウクローズボタンで閉じるとメニューのチェックも自動で外れる。

表示内容: ファイル状態・検索状態・メモリ概算・選択行のバイトプレビュー・直近のデバッグログ。

---

## 対応エンコード

| エンコード | BOM 検出 | 統計推定 |
|---|---|---|
| UTF-8 | ✓ (`EF BB BF`) | — |
| UTF-8 BOM | ✓ | — |
| UTF-16 LE | ✓ (`FF FE`) | — |
| UTF-16 BE | ✓ (`FE FF`) | — |
| Shift_JIS / CP932 | — | chardetng |

---

## SQLite インデックスキャッシュ

初回オープン時に行インデックス（各行の先頭バイトオフセット）を構築し、ローカル SQLite に保存する。

- **格納先**: `%APPDATA%\RustLogView\logview.db` (Windows) / `~/.local/share/RustLogView/logview.db` (Linux)
- **検証**: ファイルサイズ + mtime → 変化があれば xxHash3 (先頭+末尾 4 MB) で再確認
- **書き込み**: WAL モード + 単一トランザクションで高速バルクインサート

---

## ビルド

```bash
# 開発ビルド（コンソール付き）
cargo build

# リリースビルド（Windows ではコンソール非表示）
cargo build --release

# テスト
cargo test
```

Windows のリリースビルドでは `windows_subsystem = "windows"` を指定しているので、起動時にコンソールウィンドウが現れない。

### 主な依存

| クレート | 用途 |
|---|---|
| `eframe` / `egui` | GUI フレームワーク |
| `rfd` | ネイティブファイルダイアログ |
| `encoding_rs` | エンコード変換 |
| `chardetng` | エンコード統計推定 |
| `aho-corasick` | 高速文字列検索 |
| `regex` | 正規表現検索 |
| `rusqlite` (bundled) | SQLite キャッシュ |
| `xxhash-rust` | キャッシュ検証ハッシュ |
| `crossbeam-channel` | バックグラウンドスレッド通信 |
| `serde` / `serde_json` / `csv` | スキーマ・エクスポート |

同梱フォント `assets/fonts/DejaVuSansMono.ttf`（Public Domain）は等幅レンダリングと特殊グリフのために使用される。加えて `assets/fonts/NotoSansJP-Regular.otf` が存在する場合、アプリ起動時に読み込まれ、日本語フォントとして `Monospace` / `Proportional` の最優先に適用される。

---

## アーキテクチャ

DDD / SOLID に基づくレイヤー分離。

```
src/
├── domain/
│   ├── cancel.rs        # CancelToken / CancelHandle
│   └── schema.rs        # LogSchema, FieldType, SchemaRepository trait
├── infra/
│   ├── log_file.rs           # LogFile (open / read_line / search / extract / execute_query)
│   ├── encoding.rs           # BOM 検出 / chardetng / decode_bytes
│   ├── reader.rs             # FileReader (pread / seek_read による位置指定読み出し)
│   ├── index_builder.rs      # 64KB チャンクストリームスキャン
│   ├── search_engine.rs      # SearchEngine + CancelToken/Handle
│   ├── context_extractor.rs  # 前後行 + 重複窓マージ
│   ├── decoder.rs            # RawDecoder / DelimitedDecoder / JsonlDecoder
│   ├── dsl_engine.rs         # DSL パーサー + プランナ + 実行エンジン
│   ├── export_writer.rs      # text / CSV / TSV / JSONL / Project
│   ├── schema_repository.rs  # JSON ベースのスキーマ永続化 (パス正規化つき)
│   ├── settings.rs           # アプリ設定の永続化 (ウィンドウ/表示/最近使ったファイル)
│   └── cache/
│       ├── mod.rs            # CacheBackend trait
│       └── sqlite_cache.rs   # SqliteCache 実装
├── render/
│   ├── byte_renderer.rs      # ByteRenderer / DefaultRenderer
│   └── render_span.rs        # RenderSpan
├── types.rs                  # 共有型 (FileEncoding, LineIndex, SearchQuery, …)
├── error.rs                  # LogViewError (thiserror)
├── main.rs                   # エントリーポイント (windows_subsystem 設定)
├── app.rs                    # AppState / OpenFile / 全体レイアウト
└── ui/
    ├── file_panel.rs     # ファイルオープン・タブ・ドロップ受け
    ├── schema_panel.rs   # Schema: ストリップ (Apply / CSV / TSV / Save / Clear)
    ├── log_view.rs       # 仮想スクロール・固定行番号列・選択枠
    ├── search_panel.rs   # 検索条件入力・絞込・エクスポート
    ├── table_panel.rs    # スキーマ駆動の Excel ライクな列表示
    ├── detail_window.rs  # Open Detail フローティングウィンドウ
    ├── debug_window.rs   # デバッグウィンドウ (OS ネイティブビューポート)
    └── status_bar.rs     # ステータスバー
```

### 主要 trait

```rust
pub trait ByteRenderer: Send + Sync {
    fn render(&self, s: &str, config: &RenderConfig) -> Vec<RenderSpan>;
}

pub trait RowDecoder: Send + Sync {
    fn decode_row(&self, raw: &[u8]) -> Result<DecodedRow, LogViewError>;
    fn schema(&self) -> Option<&LogSchema>;
    fn policy(&self) -> DecoderPolicy;
}

pub trait CacheBackend: Send + Sync {
    fn save(&self, index: &LineIndex) -> Result<(), LogViewError>;
    fn load(&self, path: &Path) -> Result<Option<LineIndex>, LogViewError>;
    fn invalidate(&self, path: &Path) -> Result<(), LogViewError>;
}

pub trait SchemaRepository: Send + Sync {
    fn save_for_file(&self, file_path: &Path, schema: &LogSchema) -> Result<(), LogViewError>;
    fn load_for_file(&self, file_path: &Path) -> Result<Option<LogSchema>, LogViewError>;
    fn delete_for_file(&self, file_path: &Path) -> Result<(), LogViewError>;
}
```

### バックグラウンドタスク

UI スレッドからは `std::thread::spawn` で各タスクを切り出し、`crossbeam-channel` 経由でメッセージを受信する。キャンセルは `Arc<AtomicBool>` ベースの `CancelToken / CancelHandle` ペア。

| タスク | 送信メッセージ |
|---|---|
| インデックス構築 | `IndexMsg::{Progress, Done, Error}` |
| 検索 | `SearchMsg::{Match, Done, Error}` |
| DSL クエリ | `QueryMsg::{Row, Done, Error}` |

各 `OpenFile` は自身の `Receiver` を保持し、1 タブの検索キャンセルは他タブに影響しない。

---

## テスト

```
tests/
├── fixtures/
│   ├── utf8_basic.log       # 基本 UTF-8
│   ├── utf8bom_basic.log    # UTF-8 BOM
│   ├── utf16le_basic.log    # UTF-16 LE
│   ├── utf16be_basic.log    # UTF-16 BE
│   ├── shiftjis_basic.log   # Shift_JIS
│   ├── binary_mixed.log     # NUL / 不正バイト混入
│   ├── long_line.log        # 超長行
│   └── crlf_mixed.log       # LF / CRLF 混在
├── test_pipeline.rs         # E2E 統合テスト
└── test_dsl.rs              # DSL 単体／結合テスト
```

`cargo test` で全テストを実行する。


### 複数フィルタ合成規則
- UI の FilterPipeline(Contains/Regex/LineRange) は DSL より先に適用されます。
- DSL の `where` は FilterPipeline 後段で AND 合成されます。
- `context` と `select` は `where` 評価後、`limit` は最後に適用されます。
- これにより再現可能な実行順序は `filter_pipeline -> where -> context/select -> limit` です。
