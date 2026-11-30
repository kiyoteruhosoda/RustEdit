# 運用手順（エンコード切替 / DSL記法 / BinaryView）

## 1. エンコード切替
- 上部の File パネル、またはステータスバーで `Encoding` を選択し、
  `UTF-8 / UTF-8 BOM / UTF-16 LE / UTF-16 BE / Shift_JIS (CP932) / EUC-JP` を切り替える。
- 切替後はタブ単位で `decode_refresh_nonce` が更新され、行VMキャッシュが自動再構築される。
- 文字化けが残る場合は、いったん別のエンコードを選んでから目的のものを再指定する。
- EUC-JP は自動判別の対象。CP932 と EUC-JP はどちらも復号できてしまうことが
  あるため、日本語が化けている場合は手動で切り替える。

## 1.1 リロードと追従（tail -f）
- `F5`（File ▸ Reload / File パネルの `⟳ Reload`）でディスクから読み直す。
- ファイルが更新されるとステータスバーに `⟳ changed on disk (F5)` が出る。
- `Follow tail` を ON にすると、追記分だけを増分インデックスして自動で末尾へ
  追従する。上へスクロールすると `⏸ follow paused` になり、末尾へ戻ると再開する。
- ローテーションや切り詰め（ファイルが縮んだ場合）は増分ではなく全再構築になる。
  行番号の意味が変わるため、検索結果と DSL 結果はクリアされる。
- ビューアはファイルをマップしないので、開いたまま外部ツールでローテーション・
  削除できる。

## 2. DSL記法（最小運用）
- ステージは `where` / `context` / `select` / `sort` / `limit` / `export` を `|` で連結する。
  - 例: `where raw.contains("ERROR") | select lineNo, raw`
- 文字列一致は `where raw.contains("ERROR")`、正規表現は `where raw.regex("timeout|panic")` を使用。
- 前後行は `context before 1 after 1`（`context 5` で前後 5 行）を利用。
  - 例: `where raw.regex("ERROR|WARN") | context before 1 after 1 | select lineNo, raw | limit 100`
- スキーマ適用時は型付き条件が使える: `where level == "ERROR" && statusCode >= 500 | select lineNo, level, statusCode`
- 並び替え: `| sort statusCode desc`（方向省略時は `asc`）。
- 書き出し: `| export "errors.csv"`。形式は拡張子で決まる（csv / tsv / jsonl / それ以外はテキスト）。
- 列名のタイプミスはエラーとして報告される（スキーマなしの delimited / jsonl は
  行ごとに列が変わるため検証されない）。
- 構文エラーは行・列つきで DSL エディタの下に表示される。入力中は補完候補が
  チップとして並び、クリックで挿入できる。
- `highlight` ステージは未実装（`Unknown stage` エラーになる）。強調はテキスト検索側のハイライトを利用する。
- 結果は Search ビュー優先で表示され、行番号クリックで Log View にジャンプ可能。

## 2.1 結果の保存
- 検索結果は Filter パネルの `Save results…`、DSL 結果は `Save DSL rows…` から
  書き出す。形式（Plain Text / CSV / TSV / JSON Lines / Project）と
  出力エンコード（UTF-8 / UTF-8 BOM / CP932）を選べる。
- Excel で開く CSV は `CP932` か `UTF-8 BOM` を選ぶ。UTF-8（BOM なし）は
  Excel が Shift_JIS と誤認して文字化けする。

## 2.2 Table ビューの表示ソース
- Table のツールバーで `All lines` / `Search results only` / `DSL results only`
  を切り替える。検索や DSL の結果だけを列表示したいときに使う。

## 2.3 スキーマの定義
- `Edit…` で GUI スキーマエディタを開き、列名・型・区切り文字を編集する。
  `Infer columns from header` で先頭行から列名と型を推定できる。
- `Apply` は現在のタブにのみ適用、`Apply & Save` はファイルパスに紐づけて保存し、
  次に同じファイルを開いたときに自動で復元される（相対・絶対どちらのパスで
  開いても同じスキーマが読み込まれる）。
- クォート付き CSV（`"a,b",c`）は 2 列として正しく分割される。

## 3. BinaryView（非表示バイト可視化）
- 非表示文字は共通可視化ルールにより `NUL/C0/DEL/U+FFFD/改行記号` をレンダリング。
- `show_non_printable` を有効にすると、ログ行とテーブルで同一ルールを適用。
- バイナリ混在ログは Detail Window で raw を確認し、必要に応じて TSV 抽出を行う。

## 4. UI切替フラグ運用
- `new_ui_enabled` は現状フラグのみで、`true` / `false` いずれも同一の Table 実装（`table_panel::show`）を呼び出す（`show_legacy` は同実装への薄い別名）。
- 旧UI実装は残っていないため、フラグ切替による挙動差は無い。将来旧パスを復活させる場合はこの節を更新すること。
