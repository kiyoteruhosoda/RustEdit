# UI Command Policy

- UI レイヤからドメイン/インフラ処理を直接呼び出さない。
- UI 操作（Jump / DSL Execute / Reopen Encoding / 今後の Command Palette 入力）は必ず application の Command Bus を経由する。
- UI は `CommandRequest` の発行と `ResultViewModel` の描画に専念し、業務分岐は application 側に置く。
- 失敗は `CommandBusError`（Validation/Cancelled/Decode/Io）で正規化し、ステータスバーと通知パネルへ同一表現で渡す。
