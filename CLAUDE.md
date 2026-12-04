# CLAUDE.md

## 概要

- このプロジェクトはADE(Agentic Development Environment)を作成する

## 採用技術

- プログラミング言語: Rust
- 描画エンジン: gpui

## 開発環境

- 対応する system は `x86_64-linux` と `aarch64-darwin`。ビルドに必要なツールとライブラリ（Rust ツールチェイン、gpui の依存。Linux は wayland・vulkan など、macOS は Apple SDK）は Nix の devShell（`flake.nix`）で用意している
- 普段は direnv（`.envrc`）が devShell を読み込むが、Claude Code の Bash ツールは direnv を通らない。そのため `cargo` などのビルド・テスト・lint は必ず `nix develop --command` を付けて実行する
  - 例: `nix develop --command cargo test --all-targets`
  - 付けずに実行するとリンクエラーになる
- CI と同じチェック
  - `nix develop --command cargo fmt --all --check`
  - `nix develop --command cargo clippy --all-targets --locked -- -D warnings`
  - `nix develop --command cargo test --all-targets --locked`
  - `nix flake check`（treefmt を含む）と `nix build`（サンドボックス内でテストも実行する）
- devShell のコンパイラキャッシュ kache は opt-in で、使うかは開発者が決める（使い方は CONTRIBUTING.md）。Claude は `RUSTC_WRAPPER` を設定しない、`kache init` を実行しない、`.envrc` に書かない
  - 古いコミットのビルドが ``could not execute process `kache rustc -vV` `` で失敗したら（kache を devShell に入れる前のコミット）、`RUSTC_WRAPPER= nix develop --command cargo ...` で実行する
- Claude Code の hooks（`.claude/settings.json`）で次のチェックが自動で走る
  - ファイルを編集すると、`.rs` は rustfmt、`.nix` は `nix fmt` で整形される
  - 作業を終えるとき、Rust 関係の変更があれば clippy と test が走る。失敗したら直してから終える
- `python3` は入っていない。ファイル編集にスクリプトを使わず、エディタのツールを使う

## 作業について

- テスト駆動開発で行うこと。次の順番を守る
  1. テストを書く
  2. テストを実行し、期待どおりに失敗することを確認する（コンパイルエラーや `todo!()` による失敗でもよい）
  3. テストが通る最小限の実装をする
  4. テストを実行し、通ることを確認する
  5. 必要ならリファクタリングし、再びテストが通ることを確認する
- gpui のビュー（キー操作・クリック・表示の切り替えなど）も `gpui::TestAppContext` / `VisualTestContext` でテストする。「gpui に依存するからテストできない」として省かないこと

## ブランチと作業ディレクトリ

- 作業は main で直接行わず、必ず git worktree で作業ブランチごとのディレクトリを作って行う
  - 例: `git worktree add ../kugutsu-<branch> -b <branch>`
- 作業が終わってマージしたら `git worktree remove` で片付ける

## Pull Request

- PR を出したら CI を監視し、すべてのジョブが終わるまで見届ける（例: `gh pr checks <番号> --watch`）
  - CI 対象外の PR（変更ファイルがすべて base ブランチの `.github/workflows/ci.yml` の `paths-ignore` に当たる）では CI が起動せず、`gh pr checks` は no checks reported で終わる。これは正常で、監視するものはない
    - 変更ファイルは `gh api repos/<owner>/<repo>/pulls/<番号>/files --paginate --jq '.[] | .filename, (.previous_filename // empty)'` で求める。`<owner>/<repo>` は PR を出した先のリポジトリ（フォーク運用なら upstream）。GitHub はリネームの移動元も判定に使うので、移動先しか出さない `gh pr diff --name-only` は使わない
    - 変更ファイルを求められなければ、CI 対象の PR として扱う
  - CI 対象の PR で no checks reported が出たら、ランの登録待ち。少し待ってから再び監視する。10 分待ってもランが現れなければ、マージコンフリクト（`gh pr view <番号> --json mergeable`）とワークフローの承認待ち（`gh run list --commit <head SHA> --json status,conclusion` に `action_required` がある。head SHA は `gh pr view <番号> --json headRefOid --jq .headRefOid`）を調べ、解消できなければユーザーに伝える
- 失敗したジョブがあれば、ログ（例: `gh run view <run-id> --log-failed`）を読んで原因を調べる
  - 変更が原因で修正が必要なら、ローカルで直して同じチェックが通ることを確かめてから push し、再び CI を監視する
  - 不安定なテストや CI 側の一時的な問題など、変更と関係のない失敗であれば、そう判断した理由をユーザーに伝える

## コミット規約

- Conventional Commitsに準拠すること
- コミットメッセージは件名・本文ともに英語で書くこと
