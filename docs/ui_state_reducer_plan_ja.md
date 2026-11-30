# UI 状態統合 + Reducer 移行計画（DDD + Polymorphism）

## 非変更要件（既存挙動を壊さない）
- 読込: ファイル読込・再読込（エンコーディング変更含む）の完了/進捗表示を維持する。
- フィルタ: 検索結果に対する段階フィルタ（履歴/アクティブフィルタ）を維持する。
- 検索: 通常検索・Regex・DSL の実行/キャンセル/完了通知を維持する。
- タブ状態保持: タブ切替時に `selected_line` / `scroll_to_line` / `view` を保持する。

## 追加した UI 集約状態
- `WorkspaceState`: ワークスペース単位の UI コンテキスト（タブ + 表示モード）を保持。
- `TabState`: アクティブタブの識別子を保持。
- `ViewMode`: `Log/Search/Table` を UI 層の表現として抽象化。

> DDD 観点では、`AppState` を Application Service、`WorkspaceState` を UI Bounded Context の Aggregate 的なルートとして扱い、`Action` をユースケース意図として明示化。

## Action / Reducer
- `Action::CreateTab { index }`
- `Action::SwitchTab { index }`
- `Action::SwitchViewMode { mode }`

Reducer (`AppState::reduce`) を唯一の状態遷移窓口として導入し、最低限以下を移行:
- タブ作成時のアクティブ化
- タブ切替
- ViewMode 切替（Log/Search/Table）

## 既存 UI 直接更新の棚卸し（Reducer 移行対象一覧）
### 優先度 High（今回の対象）
- `src/app.rs`
  - ファイルタブクリック時の `active_file` 更新 → `Action::SwitchTab`
  - View サブタブ切替時の `file.view` 直接更新 → `Action::SwitchViewMode`
- `src/ui/file_panel.rs`
  - 既存ファイル重複オープン時のタブ切替 → `Action::SwitchTab`

### 優先度 Medium（次段移行）
- `src/ui/search_panel.rs`
  - 検索開始・フィルタ適用時の `file.view = SearchResults` を `SwitchViewMode` 化
- `src/ui/schema_panel.rs`
  - スキーマ反映時の `file.view = Table` を `SwitchViewMode` 化

### 優先度 Low（将来）
- `src/app.rs` 内の `active_file` 参照を `workspace.tabs.active_tab` に完全統一
- `close_file` 後のフォールバック ViewMode 決定を Policy 化（ポリモーフィズム）

## 操作イベント → CommandRequest → ViewModel 遷移（Command Palette 統合）

```text
[UI Event]
  ├─ Shortcut(Ctrl/Cmd+F, G, Shift+G)
  └─ Command Palette("dsl.execute" など)
           │
           ▼
  App::execute_unified_command(command_id)
           │
           ├─ (Application) CommandRequest 生成
           │     - dsl.execute             -> CommandRequest::ExecuteDsl
           │     - log.jump                -> CommandRequest::Jump
           │     - file.reopen_encoding    -> CommandRequest::ReopenWithEncoding
           │     - filter.apply            -> CommandRequest::ApplyFilter / 検索起動
           │     - filter.undo             -> CommandRequest::ClearFilter + フィルタ巻き戻し
           │     - search.next/prev        -> Action::FindNext/FindPrev
           │
           ▼
     CommandBus::dispatch(request)
           │
           ├─ Ok(CommandDispatchResult { view_model, .. })
           │       └─ OpenFile.query_result_view へ反映
           │
           └─ Err(CommandBusError)
                   └─ DebugLog / 通知系へ統一フォーマットで出力
```

- 目的: パレット入口とショートカット入口を同一コマンド語彙へ収束させ、挙動差を無くす。
- エラー表現: `CommandBusError` を UI 境界の失敗型として扱い、局所的な文字列エラー分岐を減らす。
