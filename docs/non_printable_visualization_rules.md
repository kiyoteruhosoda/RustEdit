# 非表示文字・バイナリ可視化ルール（厳密仕様）

## 目的
LogView / TableView / BinaryView（将来）で、同一 `RowHandle` を同一規則で描画する。
可視化仕様は UI 実装から分離し、`RowProjection` を正とする。

## 投影モデル
- `RowProjection.raw`: デコーダ後の生文字列
- `RowProjection.visual`: 可視化規則適用後の表示文字列
- `RowProjection.tokens`: 可視化トークン列

### トークン型
1. `Text`: 通常文字
2. `Control`: C0/DEL 制御文字、改行記号、truncated 記号
3. `Nul`: `0x00`
4. `InvalidByte`: 不正バイト置換が発生した行メタ情報
5. `ReplacementChar`: `U+FFFD`

## 表示規則
- 通常文字: そのまま表示
- NUL: `\x00`
- C0/DEL: `\xNN`（16進大文字）
- U+FFFD: `\u{FFFD}`
- 改行: 末尾に `␊` / `␍` / `␍␊`
- 省略: `[truncated]`

## 色規則
- `Text`: 既定前景色
- `Nul`: RED
- `Control`: ORANGE
- `ReplacementChar`: ORANGE
- `InvalidByte`: ORANGE（警告系）
- 改行記号: GRAY

## 優先順位（高→低）
1. トークン意味（Text/Control/Nul/InvalidByte/ReplacementChar）
2. 検索ハイライト
3. 行/セル選択ハイライト
4. 改行記号の末尾付与

## 適用範囲
- LogView: 本文描画
- TableView: raw 列描画
- BinaryView: 同一トークン規則を将来流用
