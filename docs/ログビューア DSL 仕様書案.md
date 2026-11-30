# ログビューア DSL 仕様書案

## 1. DSLの目的

本DSLは、巨大ログファイルに対して以下を行うためのログビューア専用クエリ言語である。

```text
・行抽出
・正規表現検索
・スキーマ項目による条件指定
・抽出行の前後行表示
・表示列の選択
・抽出結果の保存
```

SQL互換を目的とせず、ログ調査に必要な操作を簡潔に表現する。

---

# 2. 基本構文

```text
where <condition>
| context before <number> after <number>
| select <fields>
| limit <number>
```

例：

```text
where raw.regex("ERROR|WARN")
| context before 5 after 5
| select lineNo, raw
```

スキーマあり：

```text
where level == "ERROR" && message.contains("timeout")
| context before 10 after 20
| select lineNo, timestamp, level, message
```

---

# 3. パイプライン構造

DSLはパイプライン形式とする。

```text
<stage>
| <stage>
| <stage>
```

各ステージは前段の結果を受け取り、加工・抽出・表示範囲拡張を行う。

## 初期対応ステージ

```text
where
context
select
limit
highlight
sort
export
```

### ステージ実装分類（2026-08-15 時点）

- **実装済み**: `where`, `context`, `select`, `sort`, `limit`, `export`
- **UI側代替**: `highlight`（DSL実行系ではなく、検索結果由来のUIハイライトとして適用）

MVPでは以下を必須とする。

```text
where
context
select
limit
```

---

# 4. where句

## 4.1 目的

ログ行を抽出する条件を指定する。

```text
where <condition>
```

## 4.2 スキーマなし

スキーマがない場合は `raw` を使用する。

```text
where raw.contains("timeout")
where raw.regex("ERROR|WARN")
```

## 4.3 スキーマあり

スキーマ定義されたフィールド名を直接使用できる。

```text
where level == "ERROR"
where timestamp >= "2026-04-01 00:00:00"
where statusCode >= 500
```

---

# 5. 条件式

## 5.1 比較演算子

```text
==    等しい
!=    等しくない
>     より大きい
>=    以上
<     より小さい
<=    以下
```

例：

```text
where level == "ERROR"
where statusCode >= 500
```

---

## 5.2 論理演算子

```text
&&    AND
||    OR
!     NOT
```

例：

```text
where level == "ERROR" && message.contains("timeout")
where level == "ERROR" || level == "WARN"
where !raw.contains("DEBUG")
```

---

## 5.3 括弧

```text
where (level == "ERROR" || level == "WARN") && message.contains("timeout")
```

---

# 6. 文字列関数

## 6.1 contains

```text
where raw.contains("timeout")
where message.contains("connection")
```

## 6.2 startsWith

```text
where raw.startsWith("[ERROR]")
```

## 6.3 endsWith

```text
where raw.endsWith("failed")
```

## 6.4 regex

```text
where raw.regex("ERROR|WARN")
where message.regex("timeout|expired")
```

## 6.5 isEmpty

```text
where message.isEmpty()
```

## 6.6 isNotEmpty

```text
where message.isNotEmpty()
```

---

# 7. 特殊フィールド

スキーマ有無に関係なく、以下のフィールドを利用できる。

```text
lineNo             行番号（1 始まり）
offset             ファイル内バイトオフセット
raw                元行テキスト（改行を含まない）
byteLength         raw の UTF-8 バイト長（改行を含まない）
rawByteLength      ファイル上の行の物理バイト長（改行を含む・元エンコード基準）
hasNonPrintable    非印字文字を含むか
nonPrintableCount  非印字文字の個数
hasInvalidBytes    デコードできないバイトを含んだか
```

例：

```text
where lineNo >= 1000 && lineNo <= 2000
where offset >= 500000
where raw.regex("ERROR")
where byteLength == 5
```

## 7.1 byteLength と rawByteLength の使い分け（N-21）

`byteLength` は **`raw` と同じ基準**、すなわち行終端を除いたデコード後の
UTF-8 バイト長を返す。したがって `where byteLength == 5` は `hello` の行に
マッチし、その結果は LF / CRLF / 最終行に改行が無い、のいずれでも変わらない。

行がファイル上で占める物理的な長さ（行終端を含み、元ファイルのエンコードで
数えたバイト数）が必要な場合は `rawByteLength` を使う。

| 行の内容 | 終端 | byteLength | rawByteLength |
|---|---|---|---|
| `hello` | LF | 5 | 6 |
| `hello` | CRLF | 5 | 7 |
| `hello` | なし（最終行） | 5 | 5 |

---

# 8. context句

## 8.1 目的

抽出行の前後行を表示対象に含める。

```text
| context before <number> after <number>
```

例：

```text
where raw.contains("ERROR")
| context before 5 after 5
```

これは、ERRORに一致した行の前後5行を表示する。

---

## 8.2 beforeのみ

```text
where raw.contains("ERROR")
| context before 10
```

## 8.3 afterのみ

```text
where raw.contains("ERROR")
| context after 10
```

## 8.4 短縮形

将来拡張として、以下も許可してよい。

```text
| context 5
```

これは以下と同じ意味。

```text
| context before 5 after 5
```

---

## 8.5 重複範囲の扱い

複数の一致行の前後範囲が重複する場合、表示範囲は結合する。

例：

```text
100行目が一致、105行目が一致
context before 5 after 5
```

表示範囲：

```text
95〜110行
```

重複して同じ行を複数回表示しない。

---

# 9. select句

## 9.1 目的

表示・保存対象の列を指定する。

```text
| select lineNo, raw
```

スキーマあり：

```text
| select lineNo, timestamp, level, message
```

## 9.2 select省略時

`select` を省略した場合は以下を既定とする。

```text
lineNo, raw
```

スキーマありの場合も、初期表示は原則として `lineNo, raw` とする。

---

# 10. limit句

## 10.1 目的

最大出力件数を制限する。

```text
| limit 1000
```

## 10.2 contextとの関係

`limit` は原則として、**一致行数**に対して適用する。

例：

```text
where raw.contains("ERROR")
| limit 100
| context before 5 after 5
```

この場合、最大100件の一致行を対象に前後行を展開する。

---

# 11. highlight句

## 11.1 目的

表示時に特定文字列や正規表現を強調表示する。

## 11.2 現行実装ステータス

`highlight` 句は**DSLステージとしては未実装（構文上も未受理）**。
現行では、ハイライトはUIレイヤが検索結果をもとに適用する。

- ドメインDSLの責務: 抽出（where）/文脈展開（context）/投影（select）/件数制御（limit）
- UIの責務: 可視化（強調色・現在選択行・一致箇所のハイライト）

したがって、次のクエリは現行実装ではエラーになる。

```text
where raw.regex("ERROR|WARN")
| context before 5 after 5
| highlight regex "ERROR|WARN"   # 未受理（未知ステージ）
```

---

# 12. sort句

## 12.1 目的

結果を並び替える。

```text
| sort timestamp asc
| sort timestamp desc
| sort lineNo
```

方向は省略でき、省略時は `asc`。

## 12.2 意味論

- 列名は `select` と同じ規則で検証され、未知の列名はエラーになる（N-22）。
- 並び替えのキーは**行の元の値**から取る。既定の射影は `lineNo, raw` なので
  （§9.2）、`select` を書かずに `| sort timestamp` としてもタイムスタンプ順に
  並ぶ。キーは出力列には追加されない。
- ただし **`select` を明示していて、そこにキーが含まれない**場合はエラーに
  する。出力に無い列で並んだ結果は読み手が検証できないため。
  例: `| select lineNo | sort statusCode` → エラー。
- 比較は型に従う（integer / decimal / datetime / boolean は値順、
  それ以外は文字列順）。`null` は `asc` で末尾、`desc` で先頭に置く。
- `sort` があるとき、結果は並び替えが確定してからストリーム送出される
  （順序は全行が出揃うまで決まらないため）。巨大な結果集合では
  そのぶんメモリを使う。

---

# 13. export句

## 13.1 目的

抽出結果をファイルへ保存する。

```text
| export "result.csv"
| export "result.txt"
| export "result.jsonl"
```

## 13.2 対応形式

出力形式は**拡張子から決まる**。認識しない拡張子はテキストとして書き出す。

| 拡張子 | 形式 |
|---|---|
| `.csv` | CSV（1 行目は列名。区切り・引用符・改行を含む値はクォート） |
| `.tsv` | TSV |
| `.jsonl` / `.ndjson` / `.json` | JSON Lines（1 行 1 オブジェクト、キーは列名） |
| その他 | プレーンテキスト |

出力エンコードは UTF-8。CP932 や UTF-8 BOM が必要な場合は、UI の Save
（エンコード選択つき）を使う。

例：

```text
where level == "ERROR"
| context before 5 after 5
| select lineNo, timestamp, level, message
| export "errors.csv"
```

---

# 14. データ型

スキーマありの場合、以下の型を扱う。

```text
string
integer
decimal
datetime
boolean
```

## 14.1 string

```text
where level == "ERROR"
```

## 14.2 integer

```text
where statusCode >= 500
```

## 14.3 decimal

```text
where elapsedMs > 1000.5
```

## 14.4 datetime

```text
where timestamp >= "2026-04-01 00:00:00"
```

### 14.4.1 タイムゾーンの解釈（N-25 決定事項）

日時リテラルは 2 種類に分かれる。

| 書き方 | 例 | 意味 |
|---|---|---|
| オフセット付き | `"2026-04-01T00:00:00+09:00"`, `"…Z"` | 絶対時刻。そのまま比較する |
| **裸のリテラル**（オフセットなし） | `"2026-04-01"`, `"2026-04-01 00:00:00"`, `"2026-04-01T00:00:00"` | 壁時計の読み。**比較相手（ログ側の値）のオフセットで解釈する** |

つまり `+09:00` のタイムスタンプを持つログに対する

```text
where timestamp between "2026-04-01" and "2026-04-02"
```

は、JST の 4/1 00:00:00 〜 4/2 00:00:00 を意味する（UTC 固定で読んで 9 時間
ずれることはない）。ログ側の値にオフセットが無い場合は、その値自体が UTC
(`+00:00`) として読まれるため、裸のリテラルも UTC として解釈され、両者は
一致する。

- 日付だけのリテラルはその日の **00:00:00**（開始時刻）を指す。
  `between "2026-04-01" and "2026-04-02"` は 4/2 の 00:00:00 を含む。
- 比較相手が datetime でない場合（型不一致・`null`）は従来どおり比較不成立。
- ビューアのローカルタイムゾーンは解釈に影響しない。同じクエリと同じログ
  なら、どのマシンで実行しても同じ結果になる。

## 14.5 boolean

```text
where success == false
```

---

# 15. NULL / 欠損値

スキーマありでフィールドが存在しない、またはパースできない場合は `null` として扱う。

```text
where userId == null
where userId != null
```

関数も用意する。

```text
where userId.isNull()
where userId.isNotNull()
```

---

# 16. バイナリ混入行の扱い

NULバイトや不正バイトを含む行も検索対象にできる。

表示上は以下のように可視化する。

```text
\x00
\x1F
�
```

DSLでは `raw` に対して検索できる。

```text
where raw.contains("\\x00")
where raw.regex("\\x00|\\x1F")
```

内部的には、表示文字列検索とバイト検索を分けてもよい。

将来拡張：

```text
where bytes.contains(0x00)
```

---

# 17. コメント

クエリ内コメントは将来拡張で対応する。

```text
// ERRORのみ抽出
where level == "ERROR"
| context before 5 after 5
```

MVPでは未対応でもよい。

---

# 18. エラー仕様

以下の場合は構文エラーとする。

```text
・未知のステージ
・閉じていない文字列
・不正な正規表現
・型不一致
・不正な数値
・context の行数が負数
```

## 18.1 エラー位置

構文エラーは、**問題のあるトークンの 1 始まりの行・列**で報告する
（`DSL syntax error at line L, column C: ...`）。UI はその位置と該当行を
キャレット付きで表示する。

## 18.2 存在しないフィールド（N-22）

`select` / `where` / `sort` が参照する列名は、**列集合が事前に確定している
場合に限り**検証し、未知の名前はエラーとして報告する。黙って `null` に
落とすと、タイプミスと「該当 0 件」が区別できなくなるため。

| デコーダ | 列集合 | 未知の列名 |
|---|---|---|
| raw（スキーマなし） | 特殊フィールドのみ | エラー |
| delimited / jsonl + スキーマ | スキーマの列 | エラー |
| delimited（スキーマなし） | 行ごとに `col0..colN` | 検証しない |
| jsonl（スキーマなし） | 行ごとのキー | 検証しない |

検証しない場合、実行時に解決できなかった参照は従来どおり `null` になる。

## 18.3 文字列リテラルのエスケープ（N-20）

引用符で囲んだリテラルでは、以下のエスケープを展開する。

| 記法 | 意味 |
|---|---|
| `\\` | バックスラッシュ 1 文字 |
| `\"` | 二重引用符 |
| `\'` | 単一引用符 |
| `\n` `\r` `\t` | 改行・復帰・タブ |

**これ以外のエスケープはバックスラッシュごとそのまま残す。** `\d`、`\s`、
`\x00` といった正規表現の記法を `regex()` へ無傷で渡すためである。結果として：

```text
where raw.contains("\"hi\"")   // 『say "hi" there』にマッチする
where raw.regex("\d{3}")       // 数字 3 桁。\d はそのまま正規表現へ
where raw.contains("\x00")     // 可視化された NUL マーカーを探す
```

---

# 19. 実行モデル

## 19.1 基本モデル

```text
LogSource
  -> where
  -> limit
  -> context
  -> select
  -> sort
  -> export

（highlight はUI描画段で適用）
```

## 19.2 ステージ順の意味論（N-24 決定事項）

**ステージは記述順どおりに評価する。** 並べ替えも合成もしない。

```text
where A | limit 10 | where B
```

は「A に一致する行を上から 10 行取り、その 10 行を B で絞る」であり、
`where A && B | limit 10` とは別のクエリである。

同じステージが複数回現れた場合も、単に順に適用されるだけである。

| ステージ | 2 回目以降の意味 |
|---|---|
| `where` | 直前段の結果をさらに絞る（結果的に論理積だが、間に `limit` があれば別物） |
| `limit` | その時点の先頭 N 行に切り詰める |
| `context` | その時点の行集合を起点に前後を展開する（行はファイル順に並び直る） |
| `select` | 以降のステージが参照できる列を絞る。出力列は最後の `select` |
| `sort` | 安定ソート。`sort a \| sort b` は b が主キー・a が副キー |
| `export` | その時点の行集合を、その時点の射影で書き出す |

`select` で落とした列を後段の `where` / `sort` が参照した場合はプラン時
エラーとする（黙って `null` にしない）。

```text
select lineNo | where level == "ERROR"
→ where: field 'level' is not selected (available: lineNo)
```

### 実行上の最適化（意味論は変えない）

先頭から連続する `where` / `limit` / `select` / `export` は 1 回のスキャンに
融合される。各行の read + decode はファイル全体で 1 行につき 1 回だけ行われ
（N-26）、`context` が要求する前後行も同じスキャン中に確保する。`limit` が
満たされた時点でスキャンは打ち切られる。ただし、その `limit` より前に
`export` がある場合（`export "all.csv" | limit 10`）は打ち切らない。
`export` は「その時点の行集合」を書き出す以上、残りの行も読む必要がある。

`highlight` は UI 責務のままで、DSL の実行段には現れない。

---

# 20. クエリ例

## 20.1 ERRORを抽出

```text
where raw.contains("ERROR")
```

## 20.2 ERRORの前後5行を表示

```text
where raw.contains("ERROR")
| context before 5 after 5
```

## 20.3 ERRORまたはWARNを正規表現で抽出

```text
where raw.regex("ERROR|WARN")
| context before 3 after 3
```

## 20.4 スキーマありログでERRORのみ抽出

```text
where level == "ERROR"
| select lineNo, timestamp, level, message
```

## 20.5 タイムアウトを含むERROR

```text
where level == "ERROR" && message.contains("timeout")
| context before 10 after 10
| select lineNo, timestamp, level, message
```

## 20.6 特定行範囲だけ検索

```text
where lineNo >= 1000 && lineNo <= 5000 && raw.regex("ERROR|WARN")
```

## 20.7 抽出結果をCSV保存

```text
where level == "ERROR"
| context before 5 after 5
| select lineNo, timestamp, level, message
| export csv "errors.csv"
```

---

# 21. MVPで実装する範囲

最初は以下で十分。

```text
where
context
select
limit

== != > >= < <=
&& || !
contains
regex
lineNo
offset
raw
```

後回しでよいもの。

```text
sort
export句
highlight句
bytes検索
コメント
集計
group by
join
```

---

# 22. 方針まとめ

このDSLはSQLではなく、ログ調査専用のパイプラインDSLとする。

```text
FROM句は不要
JOINは不要
GROUP BYは初期不要
contextを第一級機能として扱う
スキーマなしでもrawで検索できる
スキーマありならフィールド条件も書ける
```

最終的な基本形はこれでよいです。

```text
where <条件>
| context before <N> after <N>
| select <列>
| limit <件数>
```


### 複数フィルタ合成規則
- UI の FilterPipeline(Contains/Regex/LineRange) は DSL より先に適用されます。
- DSL のステージは、その後段で **記述順どおり** に評価されます（§19.2 / N-24）。
- したがって再現可能な実行順序は `filter_pipeline -> DSL ステージ（記述順）` です。

### UI 側の検索オプション（R-8）

UI の Contains / Regex 検索には、DSL の `where` に対応する 2 つの修飾子が
あります。

| UI | 意味 | DSL 相当 |
|---|---|---|
| Whole word | 単語境界でのみ一致 | `raw.regex("\\bpattern\\b")` |
| NOT | 一致しない行を選ぶ | `!raw.contains("pattern")` |

`filter within results` でもこの修飾子はそのまま引き継がれます。NOT 検索は
「一致しなかった行」を選ぶため、ハイライトすべき箇所は存在しません。
