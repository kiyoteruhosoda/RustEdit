# UI State Context

## 基本方針

- UI 状態は reducer / state-machine 的に遷移を明示する。
- 重い処理・I/O は UI スレッドから分離する。
- タブ独立性（検索条件・選択行・スクロール位置）を壊さない。

## 振る舞い不変条件

- Search 結果から Log View ジャンプ時、選択行とハイライト整合性を維持。
- Context 表示（before/after）は選択行表示と矛盾させない。
- Table 表示はスキーマ状態と同期し、列解釈の不一致を起こさない。

## 見た目の決まり

- 色はすべて `crates/desk-ui/src/theme.rs` の `Palette` から取る。`Color32` を UI に直接書かない（テーマを切り替えても追従しない）。コントラストは同ファイルのテストで確かめる
- ⚠ メニューの中にコンボボックスを置かない。候補を押した瞬間にメニューの枠外扱いで閉じ、選択が確定しない（テーマが切り替わらなかった原因）。サブメニューか Settings 画面にする
- ログの行は高さを正確に `monospace_row_height` にする。`show_rows` はその値で表示範囲を計算するので、低い行があると下に描かれない領域ができる
- 画面の確認は「UI screens」ワークフローのバイナリを仮想ディスプレイで動かす。⚠ `xdotool click` は押して離すのが一瞬で、egui の「押した瞬間に閉じる」系の不具合が出ない。`mousedown` と `mouseup` の間を 0.1 秒空ける

## RustEdit（`crates/desk-shell`・`crates/plugin-edit`）

- 機能を足すときは本体を直さず、プラグインとして足す。口が足りなければ `desk_shell::plugin` を広げる（`docs/rustedit_ja.md`）
- `desk-shell` は edicore に依存しない。文書の中身を知らないことで、テキストとログを同じ土台に載せられる
- コマンドはタブの種類に合うものだけが有効（`Plugin::applies`）。合わないコマンドはメニューから消え、キーは次の持ち主へ回る
- 閉じる操作の確認には `WM_DELETE_WINDOW` を送る。`xdotool` の `windowclose` はウィンドウを壊すだけで確認画面を通らない
- ウィンドウは 1 つのプロセスの中の egui の viewport（即時描画）。プラグインと設定は全ウィンドウで 1 つ。`ShellApp` は今扱っているウィンドウを `win` に入れ、残りを `windows` に置く。「開いている文書」は `win` のもの
- `Plugin::on_documents` と `on_shutdown` には全ウィンドウの文書をまとめて渡す（Recovery が他のウィンドウの控えを消さないため）。`on_shutdown` は最後の 1 枚が閉じるときだけ。1 枚だけ閉じるのは「そのタブを全部閉じる」扱いで、Untitled も聞く
- 最初のウィンドウ（ROOT）は閉じるとアプリが終わるので、他にウィンドウがあれば中身を引き取って位置を移る
- 2 回目の起動の受け渡しは `desk_shell::instance`（Windows は名前付きパイプ、他は Unix ソケット）。`ShellApp` は `Receiver` を受け取るだけなので、試験はチャンネルで流す
- ⚠ ウィンドウなしの試験（`ctx.embed_viewports()`）では 2 枚目以降のウィンドウは描かれず、キーも届かない。試験は `split_tab`・`move_tab`・`use_window` などの口から動かす
